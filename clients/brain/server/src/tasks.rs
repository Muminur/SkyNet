//! The session's task store (`tasks/__init__.py`), in memory: active,
//! queued and done tasks and their notes. Ids come from the brain-wide
//! counter, so a reconnect never reuses one.

#[derive(Debug, Clone, PartialEq)]
pub struct Task {
    pub id: i64,
    pub title: String,
    pub status: String,
}

#[derive(Debug, Default)]
pub struct TaskStore {
    tasks: Vec<Task>,
    /// (note id, task id, text), append-only.
    notes: Vec<(u64, Option<i64>, String)>,
    /// Activation order: the newest active task wins `active()`.
    touched: u64,
    order: Vec<(i64, u64)>,
}

impl TaskStore {
    pub fn add(&mut self, id: i64, title: &str, activate: bool) -> Task {
        let mut status = "queued";
        if activate || self.active().is_none() {
            self.deactivate();
            status = "active";
        }
        let t = Task {
            id,
            title: title.into(),
            status: status.into(),
        };
        self.tasks.push(t.clone());
        self.touch(id);
        t
    }

    /// A task listed under other words from now on (its next update says so).
    pub fn retitle(&mut self, id: i64, title: &str) {
        if let Some(t) = self.tasks.iter_mut().find(|t| t.id == id) {
            t.title = title.into();
        }
    }

    fn touch(&mut self, id: i64) {
        self.touched += 1;
        self.order.retain(|(k, _)| *k != id);
        self.order.push((id, self.touched));
    }

    fn deactivate(&mut self) {
        for t in self.tasks.iter_mut().filter(|t| t.status == "active") {
            t.status = "queued".into();
        }
    }

    pub fn activate(&mut self, id: i64) -> Option<Task> {
        self.get(id)?;
        self.deactivate();
        self.set(id, "active");
        self.touch(id);
        self.get(id)
    }

    pub fn done(&mut self, id: i64) -> Option<Task> {
        self.get(id)?;
        self.set(id, "done");
        self.touch(id);
        self.get(id)
    }

    fn set(&mut self, id: i64, status: &str) {
        if let Some(t) = self.tasks.iter_mut().find(|t| t.id == id) {
            t.status = status.into();
        }
    }

    pub fn get(&self, id: i64) -> Option<Task> {
        self.tasks.iter().find(|t| t.id == id).cloned()
    }

    pub fn active(&self) -> Option<Task> {
        let mut active: Vec<&Task> = self.tasks.iter().filter(|t| t.status == "active").collect();
        let when = |id: i64| self.order.iter().find(|(k, _)| *k == id).map_or(0, |(_, w)| *w);
        active.sort_by_key(|t| std::cmp::Reverse(when(t.id)));
        active.first().map(|t| (*t).clone())
    }

    /// Every task, by id.
    pub fn list(&self) -> Vec<Task> {
        let mut v = self.tasks.clone();
        v.sort_by_key(|t| t.id);
        v
    }

    pub fn note(&mut self, text: &str, task: Option<i64>) {
        let task = task.or_else(|| self.active().map(|t| t.id));
        let id = self.notes.len() as u64 + 1;
        self.notes.push((id, task, text.into()));
    }

    /// The last ten notes of a task, oldest first.
    pub fn notes(&self, task: i64) -> Vec<String> {
        let all: Vec<&String> = self
            .notes
            .iter()
            .filter(|(_, k, _)| *k == Some(task))
            .map(|(_, _, s)| s)
            .collect();
        all[all.len().saturating_sub(10)..].iter().map(|s| (*s).clone()).collect()
    }

    /// (note id, task id) of notes after `note_id`.
    pub fn note_targets_since(&self, note_id: u64) -> Vec<(u64, Option<i64>)> {
        self.notes
            .iter()
            .filter(|(i, _, _)| *i > note_id)
            .map(|(i, k, _)| (*i, *k))
            .collect()
    }

    /// `#1 [active] title` per task not done, or "none".
    pub fn summary(&self) -> String {
        let lines: Vec<String> = self
            .list()
            .iter()
            .filter(|t| t.status != "done")
            .map(|t| format!("#{} [{}] {}", t.id, t.status, t.title))
            .collect();
        if lines.is_empty() { "none".into() } else { lines.join("\n") }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn one_active_task_and_its_notes() {
        let mut s = TaskStore::default();
        s.add(1, "a", true);
        s.add(2, "b", false);
        assert_eq!(s.active().unwrap().id, 1);
        assert_eq!(s.get(2).unwrap().status, "queued");
        s.activate(2);
        assert_eq!(s.active().unwrap().id, 2);
        assert_eq!(s.get(1).unwrap().status, "queued");
        s.note("hello", None);
        s.done(2);
        assert_eq!(s.notes(2), ["hello"]);
        assert_eq!(s.note_targets_since(0), [(1, Some(2))]);
        assert_eq!(s.summary(), "#1 [queued] a");
        for i in 0..12 {
            s.note(&format!("n{i}"), Some(1));
        }
        assert_eq!(s.notes(1).len(), 10);
        assert_eq!(s.notes(1)[9], "n11");
    }
}
