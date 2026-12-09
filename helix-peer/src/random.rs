//! A driver that edits at random

use std::time::Duration;

use helix_view::DocumentId;
use rand::{rngs::StdRng, seq::IndexedRandom, Rng, SeedableRng};

use crate::peer::{Intent, State};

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

    pub fn next(&mut self, state: &State) -> Intent {
        self.pausing = !self.pausing;
        if self.pausing {
            let pause = self.interval.mul_f64(self.rng.random_range(0.0..2.0));
            return Intent::Wait(pause);
        }
        self.setup(state)
            .or_else(|| self.churn(state))
            .unwrap_or_else(|| self.edit(state))
    }

    fn setup(&mut self, state: &State) -> Option<Intent> {
        if !state.in_session {
            return Some(match &self.ticket {
                Some(ticket) => Intent::Join(ticket.clone()),
                None => Intent::Host,
            });
        }
        if self.sharing {
            self.sharing = false;
            return Some(Intent::Share(state.focus));
        }
        if self.ticket.is_none() && self.docs > 0 {
            self.docs -= 1;
            return Some(self.create());
        }
        let unopened = state
            .shared
            .iter()
            .find(|shared| state.docs.iter().all(|doc| doc.shared != Some(shared.id)));
        if let Some(shared) = unopened {
            return Some(Intent::Open(shared.id));
        }
        // Buffers left behind by leaving or unsharing.
        let unshared = state.docs.iter().find(|doc| doc.shared.is_none());
        match unshared {
            Some(doc) if state.docs.len() > 1 => Some(Intent::Close(doc.id)),
            _ => None,
        }
    }

    fn churn(&mut self, state: &State) -> Option<Intent> {
        if self.ticket.is_none() || !self.rng.random_bool(self.churn) {
            return None;
        }
        let shared: Vec<_> = state.docs.iter().filter_map(|doc| doc.shared).collect();
        let owned: Vec<_> = state
            .docs
            .iter()
            .filter(|doc| doc.shared.is_some_and(|id| state.owns(id)))
            .map(|doc| doc.id)
            .collect();
        match self.rng.random_range(0..4) {
            0 => Some(Intent::Leave),
            1 => Some(self.create()),
            2 => owned.choose(&mut self.rng).map(|&id| Intent::Unshare(id)),
            _ => {
                let id = shared.choose(&mut self.rng)?;
                let doc = state.docs.iter().find(|doc| doc.shared == Some(*id))?;
                Some(Intent::Close(doc.id))
            }
        }
    }

    fn edit(&mut self, state: &State) -> Intent {
        let open: Vec<DocumentId> = state
            .docs
            .iter()
            .filter(|doc| doc.shared.is_some())
            .map(|doc| doc.id)
            .collect();
        let focus = state.doc(state.focus).filter(|doc| doc.shared.is_some());
        let Some(focus) = focus.filter(|_| !self.rng.random_bool(0.05)) else {
            return match open.choose(&mut self.rng) {
                Some(&id) => Intent::Focus(id),
                None => Intent::Wait(self.interval),
            };
        };

        let len = focus.text.len_chars();
        match self.rng.random_range(0..100) {
            0..45 => Intent::Type(self.words(4)),
            45..70 if len > 0 => {
                let from = self.rng.random_range(0..len);
                let to = (from + self.rng.random_range(1..=10)).min(len);
                Intent::Select { from, to }
            }
            45..85 => Intent::Delete,
            85..95 => Intent::Paste(format!("{}\n", self.words(8))),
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

#[cfg(test)]
mod tests {
    use helix_core::Rope;

    use super::*;
    use crate::peer::Doc;

    fn state(in_session: bool) -> State {
        State {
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

    fn intents(random: &mut Random, state: &State, n: usize) -> Vec<Intent> {
        (0..n).map(|_| random.next(state)).collect()
    }

    #[test]
    fn hosts_without_a_ticket() {
        let state = state(false);
        let mut random = Random::new(0, None, 1, Duration::ZERO, 0.0);
        assert_eq!(intents(&mut random, &state, 2)[1], Intent::Host);

        let ticket = Some("ticket".to_string());
        let mut random = Random::new(0, ticket, 1, Duration::ZERO, 0.0);
        assert_eq!(
            intents(&mut random, &state, 2)[1],
            Intent::Join("ticket".into())
        );
    }

    #[test]
    fn same_seed_same_intents() {
        let state = state(true);
        let ticket = || Some("ticket".to_string());
        let mut a = Random::new(7, ticket(), 0, Duration::from_millis(10), 0.5);
        let mut b = Random::new(7, ticket(), 0, Duration::from_millis(10), 0.5);
        assert_eq!(intents(&mut a, &state, 100), intents(&mut b, &state, 100));
    }
}
