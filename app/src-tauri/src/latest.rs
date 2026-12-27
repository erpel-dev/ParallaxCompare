//! Results prepared in the background, of which only the latest one started counts.

/// Keeps the result of the latest run. A run that takes longer than the one started
/// after it would otherwise replace the newer result with its own.
pub struct Latest<T> {
    started: u64,
    ready: Option<T>,
}

impl<T> Default for Latest<T> {
    fn default() -> Self {
        Latest { started: 0, ready: None }
    }
}

impl<T> Latest<T> {
    /// Begins a run, which replaces those still running; the result so far stays
    /// until this one is ready.
    pub fn start(&mut self) -> u64 {
        self.started += 1;
        self.started
    }

    pub fn is_latest(&self, run: u64) -> bool {
        run == self.started
    }

    /// Stores what `run` made, unless a newer run was started. Gives back what is
    /// not needed any more, so that it can be dropped without holding a lock.
    #[must_use = "drop it after releasing the lock"]
    pub fn finish(&mut self, run: u64, value: T) -> Option<T> {
        if self.is_latest(run) { self.ready.replace(value) } else { Some(value) }
    }

    /// Takes the result out for good: no run counts any more.
    pub fn close(&mut self) -> Option<T> {
        self.started += 1;
        self.ready.take()
    }

    pub fn get(&self) -> Option<&T> {
        self.ready.as_ref()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_late_result_does_not_replace_a_newer_one() {
        let mut latest = Latest::default();
        let (old, new) = (latest.start(), latest.start());
        assert_eq!(latest.finish(new, "new"), None);
        assert_eq!(latest.finish(old, "old"), Some("old"));
        assert_eq!(latest.get(), Some(&"new"));
    }

    #[test]
    fn an_overtaken_result_does_not_count_even_when_it_is_ready_first() {
        let mut latest = Latest::default();
        let first = latest.start();
        assert_eq!(latest.finish(first, "first"), None);
        let (old, new) = (latest.start(), latest.start());
        assert_eq!(latest.finish(old, "old"), Some("old"));
        assert_eq!(latest.get(), Some(&"first"), "the one in use stays until the latest is ready");
        assert_eq!(latest.finish(new, "new"), Some("first"));
    }

    #[test]
    fn nothing_is_stored_after_closing() {
        let mut latest = Latest::default();
        let run = latest.start();
        assert_eq!(latest.close(), None);
        assert_eq!(latest.finish(run, "late"), Some("late"));
        assert_eq!(latest.get(), None);
    }
}
