//! Where long speech is cut for Whisper, against the Python brain's function
//! (`fixtures/python.json`, `speech_split`).

use std::ops::Range;

use serde_json::Value;
use skynet_brain::speech::{cut_at_quiet, split_at_quiet};

fn cuts(v: &Value) -> Option<Vec<Range<usize>>> {
    let part = |p: &str| p.split_once('-').map(|(a, b)| a.parse().unwrap()..b.parse().unwrap()).unwrap();
    v.as_str().map(|parts| parts.split_whitespace().map(part).collect())
}

/// "143:-20 10:-40": how many, and the level or amplitude of each.
fn runs(v: &Value) -> Vec<(usize, f64)> {
    let run = |r: &str| r.split_once(':').map(|(n, x)| (n.parse().unwrap(), x.parse().unwrap())).unwrap();
    v.as_str().unwrap().split(' ').map(run).collect()
}

#[test]
fn long_speech_is_cut_where_python_cuts_it() {
    let all: Value = serde_json::from_str(include_str!("fixtures/python.json")).unwrap();
    let f = &all["speech_split"];
    let span = f["span"].as_u64().unwrap() as usize;
    let (mut wrong, mut split, mut refused) = (vec![], 0, 0);
    let mut check = |name: String, got: Option<Vec<Range<usize>>>, want: &Value| {
        let want = cuts(want);
        *(if want.is_some() { &mut split } else { &mut refused }) += 1;
        if got != want {
            wrong.push(format!("{name}: {got:?}, Python {want:?}"));
        }
    };
    for case in f["levels"].as_array().unwrap() {
        let mut levels = vec![];
        for (n, level) in runs(&case[1]) {
            levels.resize(levels.len() + n, level);
        }
        check(case[0].to_string(), cut_at_quiet(&levels, span), &case[2]);
    }
    for (i, case) in f["noisy"].as_array().unwrap().iter().enumerate() {
        let levels: Vec<f64> = case[0].as_str().unwrap().split(' ').map(|x| x.parse::<f64>().unwrap() / 10.0).collect();
        check(format!("noisy {i}"), cut_at_quiet(&levels, span), &case[1]);
    }
    for (i, case) in f["waves"].as_array().unwrap().iter().enumerate() {
        let mut wave: Vec<f32> = vec![];
        for (n, amplitude) in runs(&case[2]) {
            let level = amplitude as f32 / 32768.0;
            wave.extend((0..n).map(|i| if i % 2 == 0 { -level } else { level }));
        }
        let (rate, longest) = (case[0].as_u64().unwrap() as u32, case[1].as_u64().unwrap() as usize);
        check(format!("wave {i}"), split_at_quiet(&wave, rate, longest), &case[3]);
    }
    assert!(wrong.is_empty(), "{wrong:#?}");
    assert!(split > 20 && refused > 10, "both are covered: {split} split, {refused} refused");
}