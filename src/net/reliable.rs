//! Ordered, exactly-once delivery on top of lossy datagrams.
use std::collections::{BTreeMap, VecDeque};
use std::time::{Duration, Instant};

struct Item {
    data: Vec<u8>,
    sent: Option<Instant>,
}

/// Sending half. `base` is the oldest unacknowledged sequence number.
pub struct Tx {
    base: u32,
    q: VecDeque<Item>,
    window: usize,
    backoff: u32,
}

impl Tx {
    pub fn new(window: usize) -> Self {
        Tx { base: 0, q: VecDeque::new(), window, backoff: 0 }
    }

    pub fn push(&mut self, data: Vec<u8>) {
        self.q.push_back(Item { data, sent: None });
    }

    /// `next` is the sequence number the other side expects next.
    pub fn ack(&mut self, next: u32) {
        let n = next.wrapping_sub(self.base);
        if n == 0 || n as usize > self.q.len() {
            return; // Old, or nonsense.
        }
        self.q.drain(..n as usize);
        self.base = next;
        self.backoff = 0;
    }

    fn timeout(&self, rto: Duration) -> Duration {
        (rto * (1 << self.backoff.min(4))).min(Duration::from_millis(150))
    }

    /// Messages for the next datagram, or `None` if nothing is new or overdue.
    ///
    /// When there is a reason to send, the run starts at the *oldest* unacknowledged message. Small
    /// messages therefore ride along again for free, and one lost packet rarely costs a round trip.
    pub fn collect(&mut self, now: Instant, rto: Duration, budget: usize) -> Option<(u32, Vec<Vec<u8>>)> {
        let wait = self.timeout(rto);
        let win = self.window.min(self.q.len());
        let overdue = self.q.front().and_then(|i| i.sent).is_some_and(|t| now >= t + wait);
        let first_new = (0..win).find(|&i| self.q[i].sent.is_none());
        let start = match (overdue, first_new) {
            (true, _) => 0,
            (false, Some(n)) => {
                // Repeat the messages in flight only while that stays cheap.
                let repeat: usize = self.q.range(..n).map(|i| i.data.len() + 4).sum();
                if repeat <= 300 { 0 } else { n }
            }
            (false, None) => return None,
        };
        if overdue {
            self.backoff += 1;
        }
        let (mut used, mut items) = (0, vec![]);
        for it in self.q.range_mut(start..win) {
            used += it.data.len() + 4;
            if used > budget && !items.is_empty() {
                break;
            }
            it.sent = Some(now);
            items.push(it.data.clone());
        }
        Some((self.base.wrapping_add(start as u32), items))
    }

    pub fn has_unsent(&self) -> bool {
        self.q.iter().take(self.window).any(|i| i.sent.is_none())
    }

    pub fn deadline(&self, rto: Duration) -> Option<Instant> {
        self.q.front().and_then(|i| i.sent).map(|t| t + self.timeout(rto))
    }
}

/// Receiving half.
#[derive(Default)]
pub struct Rx {
    next: u32,
    early: BTreeMap<u32, Vec<u8>>,
}

impl Rx {
    pub fn next(&self) -> u32 {
        self.next
    }

    /// Returns the messages that became deliverable.
    pub fn accept(&mut self, first: u32, items: impl IntoIterator<Item = Vec<u8>>) -> Vec<Vec<u8>> {
        let mut out = vec![];
        for (i, data) in items.into_iter().enumerate() {
            let ahead = first.wrapping_add(i as u32).wrapping_sub(self.next);
            if ahead == 0 {
                out.push(data);
                self.next = self.next.wrapping_add(1);
                while let Some(d) = self.early.remove(&self.next) {
                    out.push(d);
                    self.next = self.next.wrapping_add(1);
                }
            } else if ahead < 1024 {
                self.early.insert(self.next.wrapping_add(ahead), data);
            }
        }
        out
    }
}
