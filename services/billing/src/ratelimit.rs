//! Fixed-window rate limits kept in memory only. Client addresses are used as map
//! keys for at most one window and are never written to disk or logs.

use std::collections::HashMap;
use std::sync::Mutex;
use std::time::{Duration, Instant};

pub struct Limiter {
    window: Duration,
    per_key: u32,
    global: u32,
    state: Mutex<(Instant, u32, HashMap<String, u32>)>,
}

impl Limiter {
    pub fn new(window: Duration, per_key: u32, global: u32) -> Self {
        Limiter {
            window,
            per_key,
            global,
            state: Mutex::new((Instant::now(), 0, HashMap::new())),
        }
    }

    /// Counts one attempt for `key`; false when over a limit.
    pub fn allow(&self, key: &str) -> bool {
        let mut st = self.state.lock().unwrap();
        if st.0.elapsed() >= self.window {
            *st = (Instant::now(), 0, HashMap::new());
        }
        if st.1 >= self.global {
            return false;
        }
        let n = st.2.entry(key.to_string()).or_insert(0);
        if *n >= self.per_key {
            return false;
        }
        *n += 1;
        st.1 += 1;
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn limits() {
        let l = Limiter::new(Duration::from_secs(60), 2, 3);
        assert!(l.allow("a"));
        assert!(l.allow("a"));
        assert!(!l.allow("a"));
        assert!(l.allow("b"));
        assert!(!l.allow("c")); // global
        let l = Limiter::new(Duration::from_millis(1), 1, 10);
        assert!(l.allow("a"));
        std::thread::sleep(Duration::from_millis(5));
        assert!(l.allow("a"));
    }
}
