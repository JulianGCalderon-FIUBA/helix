//! A driver that edits at random, pausing between intents.
//!
//! Without a ticket it hosts and shares the documents. With one it joins and
//! opens everything shared. Churn (joining, leaving, sharing and closing)
//! comes only from joiners, so the host's documents last the whole run.

use std::time::Duration;

use helix_view::DocumentId;
use rand::{rngs::StdRng, seq::IndexedRandom, Rng, SeedableRng};

use crate::peer::{Driver, Intent, Observation, Side};

const WORDS: &[&str] = &[
    "the", "peer", "edits", "a", "shared", "buffer", "while", "others", "type", "fn", "let", "x",
    "=", "{", "}", "(", ")", ";", "ñandú", "café", "日本", "🦀",
];

pub struct Random {
    rng: StdRng,
    ticket: Option<String>,
    /// Documents the host has yet to create.
    docs: usize,
    interval: Duration,
    churn: f64,
    /// Whether the buffer just created should be shared.
    sharing: bool,
    pausing: bool,
}

impl Random {
    pub fn new(
        seed: u64,
        ticket: Option<String>,
        docs: usize,
        interval: Duration,
        churn: f64,
    ) -> Self {
        Self {
            rng: StdRng::seed_from_u64(seed),
            ticket,
            docs,
            interval,
            churn,
            sharing: false,
            pausing: false,
        }
    }

    fn setup(&mut self, obs: &Observation) -> Option<Intent> {
        if !obs.in_session {
            return Some(match &self.ticket {
                Some(ticket) => Intent::Join(ticket.clone()),
                None => Intent::Host,
            });
        }
        if self.sharing {
            self.sharing = false;
            return Some(Intent::Share(obs.focus));
        }
        if self.ticket.is_none() && self.docs > 0 {
            self.docs -= 1;
            return Some(self.create());
        }
        let unopened = obs
            .shared
            .iter()
            .find(|shared| obs.docs.iter().all(|doc| doc.shared != Some(shared.id)));
        if let Some(shared) = unopened {
            return Some(Intent::Open(shared.id));
        }
        // Buffers left behind by leaving or unsharing.
        let unshared = obs.docs.iter().find(|doc| doc.shared.is_none());
        match unshared {
            Some(doc) if obs.docs.len() > 1 => Some(Intent::Close(doc.id)),
            _ => None,
        }
    }

    fn churn(&mut self, obs: &Observation) -> Option<Intent> {
        if self.ticket.is_none() || !self.rng.random_bool(self.churn) {
            return None;
        }
        let shared: Vec<_> = obs.docs.iter().filter_map(|doc| doc.shared).collect();
        let owned: Vec<_> = obs
            .docs
            .iter()
            .filter(|doc| doc.shared.is_some_and(|id| obs.owns(id)))
            .map(|doc| doc.id)
            .collect();
        match self.rng.random_range(0..4) {
            0 => Some(Intent::Leave),
            1 => Some(self.create()),
            2 => owned.choose(&mut self.rng).map(|&id| Intent::Unshare(id)),
            _ => {
                let id = shared.choose(&mut self.rng)?;
                let doc = obs.docs.iter().find(|doc| doc.shared == Some(*id))?;
                Some(Intent::Close(doc.id))
            }
        }
    }

    fn edit(&mut self, obs: &Observation) -> Intent {
        let open: Vec<DocumentId> = obs
            .docs
            .iter()
            .filter(|doc| doc.shared.is_some())
            .map(|doc| doc.id)
            .collect();
        let focus = obs.doc(obs.focus).filter(|doc| doc.shared.is_some());
        let Some(focus) = focus.filter(|_| !self.rng.random_bool(0.05)) else {
            return match open.choose(&mut self.rng) {
                Some(&id) => Intent::Focus(id),
                None => Intent::Wait(self.interval),
            };
        };

        match self.rng.random_range(0..100) {
            0..40 => Intent::Type(self.words(4)),
            40..60 => self.select(&focus.text.to_string()),
            60..75 => Intent::Delete,
            75..85 => Intent::Replace(self.words(3)),
            85..92 => Intent::Paste(format!("{}\n", self.words(8))),
            92..97 => Intent::Collapse(if self.rng.random() {
                Side::Start
            } else {
                Side::End
            }),
            _ => Intent::Undo,
        }
    }

    fn create(&mut self) -> Intent {
        self.sharing = true;
        Intent::Create {
            path: format!("{:08x}.txt", self.rng.random::<u32>()).into(),
            text: format!("{}\n", self.words(8)),
        }
    }

    /// Selects a few characters somewhere in the text.
    fn select(&mut self, text: &str) -> Intent {
        let chars: Vec<char> = text.chars().collect();
        if chars.is_empty() {
            return Intent::Type(self.words(4));
        }
        let start = self.rng.random_range(0..chars.len());
        let end = (start + self.rng.random_range(1..=10)).min(chars.len());
        let find: String = chars[start..end].iter().collect();
        let byte = chars[..start].iter().map(|c| c.len_utf8()).sum();
        let nth = text
            .match_indices(&find)
            .take_while(|(i, _)| *i < byte)
            .count();
        Intent::Select { find, nth }
    }

    fn words(&mut self, max: usize) -> String {
        let count = self.rng.random_range(1..=max);
        (0..count)
            .map(|_| {
                let sep = if self.rng.random_bool(0.1) { "\n" } else { " " };
                format!("{sep}{}", WORDS.choose(&mut self.rng).unwrap())
            })
            .collect()
    }
}

impl Driver for Random {
    fn next(&mut self, obs: &Observation) -> Intent {
        self.pausing = !self.pausing;
        if self.pausing {
            let pause = self.interval.mul_f64(self.rng.random_range(0.0..2.0));
            return Intent::Wait(pause);
        }
        self.setup(obs)
            .or_else(|| self.churn(obs))
            .unwrap_or_else(|| self.edit(obs))
    }
}

#[cfg(test)]
mod tests {
    use helix_core::Rope;

    use super::*;
    use crate::peer::Doc;

    fn observation(in_session: bool) -> Observation {
        Observation {
            in_session,
            shared: Vec::new(),
            docs: vec![Doc {
                id: DocumentId::default(),
                shared: None,
                text: Rope::from("hello world"),
            }],
            focus: DocumentId::default(),
        }
    }

    fn intents(random: &mut Random, obs: &Observation, n: usize) -> Vec<Intent> {
        (0..n).map(|_| random.next(obs)).collect()
    }

    #[test]
    fn hosts_without_a_ticket() {
        let obs = observation(false);
        let mut random = Random::new(0, None, 1, Duration::ZERO, 0.0);
        assert_eq!(intents(&mut random, &obs, 2)[1], Intent::Host);

        let ticket = Some("ticket".to_string());
        let mut random = Random::new(0, ticket, 1, Duration::ZERO, 0.0);
        assert_eq!(
            intents(&mut random, &obs, 2)[1],
            Intent::Join("ticket".into())
        );
    }

    #[test]
    fn same_seed_same_intents() {
        let obs = observation(true);
        let ticket = || Some("ticket".to_string());
        let mut a = Random::new(7, ticket(), 0, Duration::from_millis(10), 0.5);
        let mut b = Random::new(7, ticket(), 0, Duration::from_millis(10), 0.5);
        assert_eq!(intents(&mut a, &obs, 100), intents(&mut b, &obs, 100));
    }
}
