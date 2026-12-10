//! A driver that edits at random

use std::{collections::VecDeque, time::Duration};

use helix_view::DocumentId;
use rand::{rngs::StdRng, seq::IndexedRandom, Rng, SeedableRng};

use crate::peer::{Intent, State};

#[rustfmt::skip]
const WORDS: &[&str] = &[
    "the", "a", "peer", "edits", "shared", "buffer", "while", "others", "type", "quickly",
    "cursor", "line", "session", "merge", "conflict", "again", "never", "always", "together",
    "fn", "let", "mut", "if", "else", "match", "return", "struct", "impl", "for", "in", "x", "y",
    "count", "=", "==", "=>", "->", "::", "+", "-", "*", "&&", "{", "}", "(", ")", "[", "]", ";",
    ",", ".", "\"", "'", "//", "\t",
    "ñandú", "café", "naïve", "Straße", "œuvre", "e\u{301}", "日本", "東京", "한국어", "Привет",
    "مرحبا", "שלום", "🦀", "🎉", "👍🏽", "👩‍💻", "🇦🇷",
];

/// The documents the host shares.
const DOCS: usize = 2;
/// The chance that a joiner's next step changes the session.
const CHURN: f64 = 0.05;

pub struct Random {
    rng: StdRng,
    ticket: Option<String>,
    interval: Duration,
    planned: VecDeque<Intent>,
}

impl Random {
    pub fn new(ticket: Option<String>, interval: Duration) -> Self {
        let mut random = Self {
            rng: StdRng::from_os_rng(),
            ticket,
            interval,
            planned: VecDeque::new(),
        };
        if random.ticket.is_none() {
            random.planned.push_back(Intent::Host);
            for _ in 0..DOCS {
                let create = random.create();
                random.planned.extend(create);
            }
        }
        random
    }

    pub fn next(&mut self, state: &State) -> Intent {
        if self.planned.is_empty() {
            let mut plan = self.setup(state);
            if plan.is_empty() {
                plan = self.churn(state);
            }
            if plan.is_empty() {
                plan = self.edit(state);
            }
            let pause = self.interval.mul_f64(self.rng.random_range(0.0..2.0));
            self.planned.extend(plan);
            self.planned.push_back(Intent::Wait(pause));
        }
        self.planned.pop_front().unwrap()
    }

    /// Gets the peer ready to edit
    fn setup(&mut self, state: &State) -> Vec<Intent> {
        if !state.in_session {
            return self.ticket.iter().cloned().map(Intent::Join).collect();
        }
        let unopened = state
            .shared
            .iter()
            .find(|shared| state.docs.iter().all(|doc| doc.shared != Some(shared.id)));
        if let Some(shared) = unopened {
            return vec![Intent::Open(shared.id)];
        }
        // Buffers left behind by leaving or unsharing.
        let unshared = state.docs.iter().find(|doc| doc.shared.is_none());
        match unshared {
            Some(doc) if state.docs.len() > 1 => vec![Intent::Close(doc.id)],
            _ => Vec::new(),
        }
    }

    /// Changes the session at random. Only joiners churn.
    fn churn(&mut self, state: &State) -> Vec<Intent> {
        if self.ticket.is_none() || !self.rng.random_bool(CHURN) {
            return Vec::new();
        }
        let shared: Vec<_> = state
            .docs
            .iter()
            .filter(|doc| doc.shared.is_some())
            .map(|doc| doc.id)
            .collect();
        let owned: Vec<_> = state
            .docs
            .iter()
            .filter(|doc| doc.shared.is_some_and(|id| state.owns(id)))
            .map(|doc| doc.id)
            .collect();
        match self.rng.random_range(0..4) {
            0 => vec![Intent::Leave],
            1 => self.create(),
            2 => owned
                .choose(&mut self.rng)
                .map(|&id| vec![Intent::Focus(id), Intent::Unshare])
                .unwrap_or_default(),
            _ => shared
                .choose(&mut self.rng)
                .map(|&id| vec![Intent::Close(id)])
                .unwrap_or_default(),
        }
    }

    /// Changes the text of a shared buffer at random.
    fn edit(&mut self, state: &State) -> Vec<Intent> {
        let open: Vec<DocumentId> = state
            .docs
            .iter()
            .filter(|doc| doc.shared.is_some())
            .map(|doc| doc.id)
            .collect();
        let focus = state.doc(state.focus).filter(|doc| doc.shared.is_some());
        let Some(focus) = focus.filter(|_| !self.rng.random_bool(0.05)) else {
            return match open.choose(&mut self.rng) {
                Some(&id) => vec![Intent::Focus(id)],
                None => Vec::new(),
            };
        };

        let len = focus.text.len_chars();
        let edit = match self.rng.random_range(0..100) {
            0..45 => Intent::Type(self.words(4)),
            45..70 if len > 0 => {
                let from = self.rng.random_range(0..len);
                let to = (from + self.rng.random_range(1..=10)).min(len);
                Intent::Select { from, to }
            }
            45..85 => Intent::Delete,
            85..95 => Intent::Paste(format!("{}\n", self.words(8))),
            _ => Intent::Undo,
        };
        vec![edit]
    }

    fn create(&mut self) -> Vec<Intent> {
        let create = Intent::Create {
            path: format!("{:08x}.txt", self.rng.random::<u32>()).into(),
            text: format!("{}\n", self.words(8)),
        };
        vec![create, Intent::Share]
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
