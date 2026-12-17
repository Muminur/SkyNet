//! Continuous voice (`audio/voice.py`): audio chunks -> VAD -> partial and
//! final transcripts -> "is this speech for me" -> callbacks.
//!
//! While someone speaks, the utterance so far is transcribed every
//! `partial_every_s`; once a partial is both addressed to the agent and a
//! complete request (`addressed_to_agent` and `intent_complete`, the smaller
//! probability) at `act_threshold` or more, `on_intent` fires before the
//! utterance ends. The final transcript follows through `on_final`. Speech
//! nobody could judge as addressed never starts anything.
//!
//! Python runs partials concurrently with the audio; here they run in
//! order between chunks (the same decisions, later in wall time).

use std::time::Instant;

use crate::audio::{EarlyTranscriber, EnergyVad, VadEvent, clean_transcript};
use crate::decider::{Decider, Kind, Question, addressed_to_agent};
use crate::stt::{Stt, failure_reason};

pub fn intent_complete() -> Question {
    Question {
        name: "intent_complete".into(),
        kind: Kind::Predicate,
        instructions: "This is a partial live transcript; the speaker may still be talking. Does it already contain \
                       a complete, actionable request (what to do and on what), so an assistant could start acting \
                       now without waiting for the rest?"
            .into(),
        options: None,
        levels: None,
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct VoiceEvent {
    /// partial | intent | final | ignored | stt_error
    pub kind: String,
    pub text: String,
    pub probability: Option<f64>,
}

pub struct VoicePipeline<'a> {
    pub stt: std::sync::Arc<dyn Stt>,
    pub decider: Option<&'a mut dyn Decider>,
    pub partial_every_s: f64,
    pub act_threshold: f64,
    pub min_words_for_intent: usize,
    /// Transcribe the final in the VAD's hangover pause.
    pub early: bool,
    pub events: Vec<VoiceEvent>,
    pub stt_failures: Vec<String>,
    pub had_final_decision_failure: bool,
    fired: bool,
}

impl<'a> VoicePipeline<'a> {
    pub fn new(stt: std::sync::Arc<dyn Stt>, decider: Option<&'a mut dyn Decider>) -> VoicePipeline<'a> {
        VoicePipeline {
            stt,
            decider,
            partial_every_s: 1.0,
            act_threshold: 0.7,
            min_words_for_intent: 4,
            early: false,
            events: vec![],
            stt_failures: vec![],
            had_final_decision_failure: false,
            fired: false,
        }
    }

    /// P(addressed to the agent); for partials the smaller of that and
    /// `intent_complete`. None when a decider failed or gave no answer.
    fn addressed(&mut self, text: &str, partial: bool) -> Option<f64> {
        let Some(d) = self.decider.as_deref_mut() else { return Some(1.0) };
        let mut qs = vec![addressed_to_agent()];
        if partial {
            qs.push(intent_complete());
        }
        let answers = d.decide(&qs, text, &[], Some(std::time::Duration::from_secs(5))).ok()?;
        answers.iter().filter_map(|a| a.probability).reduce(f64::min)
    }

    /// Run over `chunks` of (PCM16, rate); `on_intent` and `on_final` get the text.
    pub fn run(
        &mut self,
        chunks: impl IntoIterator<Item = (Vec<u8>, u32)>,
        on_intent: &mut dyn FnMut(&str),
        on_final: &mut dyn FnMut(&str),
    ) -> Vec<VoiceEvent> {
        let mut vad: Option<EnergyVad> = None;
        let mut last_partial = Instant::now();
        let mut accept = false;
        let mut early: Option<EarlyTranscriber> = None;
        let mut rate = 16_000;
        self.had_final_decision_failure = false;
        self.fired = false;
        for (pcm, r) in chunks {
            rate = r;
            let v = vad.get_or_insert_with(|| EnergyVad::new(r));
            let due = accept && last_partial.elapsed().as_secs_f64() >= self.partial_every_s;
            let evs = v.feed(&pcm, due);
            let noise = v.noise_db;
            let mut fed = false;
            for ev in evs {
                match ev {
                    VadEvent::Start => {
                        if self.early {
                            let mut e = EarlyTranscriber::new(self.stt.clone(), r);
                            e.noise_db = noise;
                            early = Some(e);
                        }
                        fed = true;
                        accept = true;
                        last_partial = Instant::now();
                        self.fired = false;
                    }
                    VadEvent::Speech(snapshot) => {
                        if let Some(e) = &mut early
                            && !fed
                        {
                            let s = snapshot.clone();
                            e.feed(&pcm, move || s);
                            fed = true;
                        }
                        last_partial = Instant::now();
                        self.partial(&snapshot, r, on_intent);
                    }
                    VadEvent::End(all) => {
                        if let Some(e) = &mut early
                            && !fed
                        {
                            let s = all.clone();
                            e.feed(&pcm, move || s);
                            fed = true;
                        }
                        accept = false;
                        let current = early.take();
                        self.finish(&all, r, current, on_intent, on_final);
                        self.fired = false;
                    }
                }
            }
            if let (Some(e), Some(v)) = (&mut early, &vad)
                && !fed
            {
                e.feed(&pcm, || v.utterance());
            }
        }
        if let Some(v) = &mut vad {
            for ev in v.flush() {
                if let VadEvent::End(all) = ev {
                    let current = early.take();
                    self.finish(&all, rate, current, on_intent, on_final);
                }
            }
        }
        self.events.clone()
    }

    fn partial(&mut self, pcm: &[u8], rate: u32, on_intent: &mut dyn FnMut(&str)) {
        let Ok(text) = self.stt.transcribe(pcm, rate) else { return };
        let text = clean_transcript(&text);
        self.events.push(VoiceEvent {
            kind: "partial".into(),
            text: text.clone(),
            probability: None,
        });
        if self.fired || text.split_whitespace().count() < self.min_words_for_intent {
            return;
        }
        if let Some(p) = self.addressed(&text, true)
            && p >= self.act_threshold
        {
            self.fired = true;
            self.events.push(VoiceEvent {
                kind: "intent".into(),
                text: text.clone(),
                probability: Some(p),
            });
            on_intent(&text);
        }
    }

    fn finish(
        &mut self,
        pcm: &[u8],
        rate: u32,
        early: Option<EarlyTranscriber>,
        on_intent: &mut dyn FnMut(&str),
        on_final: &mut dyn FnMut(&str),
    ) {
        let text = match early.and_then(|mut e| e.take()) {
            Some(t) => Ok(t),
            None => self.stt.transcribe(pcm, rate),
        };
        let text = match text {
            Ok(t) => clean_transcript(&t),
            Err(e) => {
                let reason = failure_reason(&e);
                self.stt_failures.push(reason.clone());
                self.events.push(VoiceEvent {
                    kind: "stt_error".into(),
                    text: reason,
                    probability: None,
                });
                return;
            }
        };
        if text.is_empty() {
            return;
        }
        let p = if self.fired { Some(1.0) } else { self.addressed(&text, false) };
        if p.is_none() {
            self.had_final_decision_failure = true; // fail closed
        }
        let kind = if p.is_some_and(|p| p >= 0.5) { "final" } else { "ignored" };
        self.events.push(VoiceEvent {
            kind: kind.into(),
            text: text.clone(),
            probability: p,
        });
        if kind == "final" {
            if !self.fired {
                self.fired = true;
                on_intent(&text);
            }
            on_final(&text);
        }
    }
}
