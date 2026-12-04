//! A headless editor that acts out intents from a driver.
//!
//! Intents change the editor's documents like commands do, so the editor's
//! own glue syncs them with the session. Typing is spread out in time, and the
//! editor handles network events while it waits.

use std::{
    collections::BTreeMap,
    hash::{DefaultHasher, Hash, Hasher},
    path::PathBuf,
    sync::Arc,
    time::Duration,
};

use anyhow::{anyhow, ensure, Context, Result};
use arc_swap::{access::Map, ArcSwap};
use helix_core::{Range, Rope, Selection, Transaction};
use helix_loader::workspace_trust::WorkspaceTrust;
use helix_p2p::wire::SharedId;
use helix_term::{compositor::Compositor, config::Config, job::Jobs};
use helix_view::{
    current, current_ref, doc, doc_mut,
    editor::{self, Action, EditorEvent},
    graphics::Rect,
    p2p, theme, DocumentId, Editor,
};
use serde::Serialize;
use tokio::time::{timeout, timeout_at, Instant};

const JOIN_TIMEOUT: Duration = Duration::from_secs(30);

#[derive(Debug, Clone, PartialEq)]
pub enum Intent {
    Host,
    Join(String),
    Leave,
    Create { path: PathBuf, text: String },
    Share(DocumentId),
    Unshare(DocumentId),
    Open(SharedId),
    Close(DocumentId),
    Focus(DocumentId),
    Select { find: String, nth: usize },
    Collapse(Side),
    Type(String),
    Replace(String),
    Delete,
    Paste(String),
    Undo,
    Wait(Duration),
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Side {
    Start,
    End,
}

/// What a driver sees before choosing the next intent.
pub struct Observation {
    pub in_session: bool,
    pub shared: Vec<Shared>,
    pub docs: Vec<Doc>,
    pub focus: DocumentId,
}

pub struct Shared {
    pub id: SharedId,
    pub owned: bool,
}

pub struct Doc {
    pub id: DocumentId,
    pub shared: Option<SharedId>,
    pub text: Rope,
}

impl Observation {
    pub fn doc(&self, id: DocumentId) -> Option<&Doc> {
        self.docs.iter().find(|doc| doc.id == id)
    }

    pub fn owns(&self, id: SharedId) -> bool {
        self.shared
            .iter()
            .any(|shared| shared.id == id && shared.owned)
    }
}

pub trait Driver {
    fn next(&mut self, obs: &Observation) -> Intent;
}

#[derive(Serialize)]
pub struct Report {
    name: Option<String>,
    in_session: bool,
    /// The intent the end of the run cut off, such as a join still waiting.
    interrupted: Option<String>,
    intents: usize,
    errors: BTreeMap<String, usize>,
    docs: Vec<DocReport>,
}

#[derive(Serialize)]
struct DocReport {
    id: String,
    chars: usize,
    hash: String,
    matches_replica: bool,
}

pub struct Peer {
    editor: Editor,
    compositor: Compositor,
    jobs: Jobs,
    typing: Duration,
    intents: usize,
    interrupted: Option<String>,
    errors: BTreeMap<String, usize>,
}

impl Peer {
    pub fn new(mut config: editor::Config, typing: Duration) -> Self {
        config.lsp.enable = false;
        config.word_completion.enable = false;
        // Editor hooks queue jobs here.
        let jobs = Jobs::new();
        let area = Rect::new(0, 0, 120, 40);
        let config = Arc::new(ArcSwap::from_pointee(Config {
            editor: config,
            ..Default::default()
        }));

        let handlers = helix_term::setup_handlers(config.clone());
        let mut editor = Editor::new(
            area,
            Arc::new(theme::Loader::new(&[])),
            Arc::new(ArcSwap::from_pointee(
                helix_core::config::default_lang_loader(),
            )),
            Arc::new(Map::new(config, |config: &Config| &config.editor)),
            handlers,
            WorkspaceTrust::fully_trusted(),
        );
        if let Some(p2p) = &editor.p2p {
            p2p::register_hooks(p2p);
        }
        editor.new_file(Action::VerticalSplit);

        Self {
            editor,
            compositor: Compositor::new(area),
            jobs,
            typing,
            intents: 0,
            interrupted: None,
            errors: BTreeMap::new(),
        }
    }

    /// Acts until `duration` is up, then waits `quiet` for edits to settle.
    pub async fn run(&mut self, driver: &mut impl Driver, duration: Duration, quiet: Duration) {
        let end = Instant::now() + duration;
        while Instant::now() < end {
            let intent = driver.next(&self.observe());
            log::debug!("{intent:?}");
            self.intents += 1;
            let debug = format!("{intent:?}");
            match timeout_at(end, self.perform(intent)).await {
                Ok(Ok(())) => {}
                Ok(Err(err)) => {
                    log::warn!("{err:#}");
                    *self.errors.entry(format!("{err:#}")).or_default() += 1;
                }
                // Just the variant, without a ticket or text.
                Err(_) => self.interrupted = debug.split(['(', ' ']).next().map(Into::into),
            }
        }
        self.idle(quiet).await;
    }

    pub fn observe(&self) -> Observation {
        let session = self.editor.session().ok();
        Observation {
            in_session: session.is_some(),
            shared: session.map_or_else(Vec::new, |session| {
                session
                    .documents()
                    .keys()
                    .map(|&id| Shared {
                        id,
                        owned: session.owns(id),
                    })
                    .collect()
            }),
            docs: self
                .editor
                .documents()
                .map(|doc| Doc {
                    id: doc.id(),
                    shared: doc.shared,
                    text: doc.text().clone(),
                })
                .collect(),
            focus: doc!(self.editor).id(),
        }
    }

    pub fn report(&self) -> Report {
        let session = self.editor.session().ok();
        let docs = self
            .editor
            .documents()
            .filter_map(|doc| {
                let id = doc.shared?;
                let text = doc.text().to_string();
                let replica = session.and_then(|session| session.replica_text(id));
                let mut hasher = DefaultHasher::new();
                text.hash(&mut hasher);
                Some(DocReport {
                    id: id.topic().to_string(),
                    chars: doc.text().len_chars(),
                    hash: format!("{:016x}", hasher.finish()),
                    matches_replica: replica.as_ref() == Some(&text),
                })
            })
            .collect();
        Report {
            name: self.editor.config().p2p.name.clone(),
            in_session: session.is_some(),
            interrupted: self.interrupted.clone(),
            intents: self.intents,
            errors: self.errors.clone(),
            docs,
        }
    }

    pub async fn perform(&mut self, intent: Intent) -> Result<()> {
        match intent {
            Intent::Host => {
                let ticket = self.editor.session_ticket()?.await;
                println!("{ticket}");
            }
            Intent::Join(ticket) => {
                let start = Instant::now();
                let joined = self.editor.join_session(&ticket)?;
                let result = timeout(JOIN_TIMEOUT, joined)
                    .await
                    .context("timed out joining")
                    .and_then(|joined| joined);
                if result.is_err() {
                    self.editor.leave_session()?;
                }
                result?;
                log::info!("joined in {:?}", start.elapsed());
            }
            Intent::Leave => self.editor.leave_session()?,
            Intent::Create { path, text } => {
                self.editor.new_file(Action::Replace);
                let doc = doc_mut!(self.editor);
                doc.set_path(Some(&path));
                let len = doc.text().len_chars();
                self.change(0, len, Some(&text), Selection::point(0));
            }
            Intent::Share(id) => {
                self.editor.share_document(id)?;
            }
            Intent::Unshare(id) => self.editor.unshare_document(id)?,
            Intent::Open(id) => self.editor.open_shared_document(id, Action::Replace)?,
            Intent::Close(id) => self
                .editor
                .close_document(id, true)
                .map_err(|_| anyhow!("no such buffer"))?,
            Intent::Focus(id) => {
                self.editor.document(id).context("no such buffer")?;
                self.editor.switch(id, Action::Replace);
            }
            Intent::Select { find, nth } => {
                let (view, doc) = current!(self.editor);
                let text = doc.text().to_string();
                let (start, _) = text.match_indices(&find).nth(nth).context("not found")?;
                let start = doc.text().byte_to_char(start);
                let end = start + find.chars().count();
                doc.set_selection(view.id, Selection::single(start, end));
            }
            Intent::Collapse(side) => {
                let (view, doc) = current!(self.editor);
                let range = doc.selection(view.id).primary();
                let pos = match side {
                    Side::Start => range.from(),
                    Side::End => range.cursor(doc.text().slice(..)),
                };
                doc.set_selection(view.id, Selection::point(pos));
            }
            Intent::Type(text) => self.type_out(&text).await,
            Intent::Replace(text) => {
                let range = self.selection();
                self.change(
                    range.from(),
                    range.to(),
                    None,
                    Selection::point(range.from()),
                );
                self.type_out(&text).await;
            }
            Intent::Delete => {
                let range = self.selection();
                self.change(
                    range.from(),
                    range.to(),
                    None,
                    Selection::point(range.from()),
                );
            }
            Intent::Paste(text) => {
                let pos = self.selection().to();
                let end = pos + text.chars().count();
                self.change(pos, pos, Some(&text), Selection::single(pos, end));
            }
            Intent::Undo => {
                let (view, doc) = current!(self.editor);
                ensure!(doc.undo(view), "nothing to undo");
            }
            Intent::Wait(duration) => self.idle(duration).await,
        }

        let (view, doc) = current!(self.editor);
        doc.append_changes_to_history(view);
        helix_event::request_redraw();
        Ok(())
    }

    /// Types before the selection, like insert mode.
    async fn type_out(&mut self, text: &str) {
        for char in text.chars() {
            let range = self.selection();
            let selection = Selection::single(range.anchor + 1, range.head + 1);
            let pos = range.from();
            self.change(pos, pos, Some(char.encode_utf8(&mut [0; 4])), selection);
            helix_event::request_redraw();
            self.idle(self.typing).await;
        }
    }

    fn change(&mut self, from: usize, to: usize, text: Option<&str>, selection: Selection) {
        let (view, doc) = current!(self.editor);
        let changes = [(from, to, text.map(Into::into))].into_iter();
        let transaction = Transaction::change(doc.text(), changes).with_selection(selection);
        doc.apply(&transaction, view.id);
    }

    fn selection(&self) -> Range {
        let (view, doc) = current_ref!(self.editor);
        doc.selection(view.id).primary()
    }

    async fn idle(&mut self, duration: Duration) {
        let deadline = Instant::now() + duration;
        // A ready event wins over the timeout, so a busy peer would never stop.
        while Instant::now() < deadline {
            if timeout_at(deadline, self.handle_event()).await.is_err() {
                break;
            }
        }
    }

    /// Handles what hx's event loop would, short of input and rendering.
    async fn handle_event(&mut self) {
        tokio::select! {
            Some(callback) = self.jobs.callbacks.recv() => {
                let call = Ok(Some(callback));
                if let Some(job) = self.jobs.handle_callback(&mut self.editor, &mut self.compositor, call) {
                    self.jobs.add(job);
                }
            }
            Some(_) = self.jobs.status_messages.recv() => {}
            event = self.editor.wait_event() => match event {
                EditorEvent::P2pEvent(event) => {
                    self.editor.handle_p2p_event(event);
                    helix_event::request_redraw();
                }
                // hx shares where its cursor is when it renders.
                EditorEvent::Redraw => {
                    self.editor.needs_redraw = false;
                    helix_event::start_frame();
                    self.editor.sync_focus();
                }
                EditorEvent::IdleTimer => self.editor.clear_idle_timer(),
                _ => {}
            },
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn peer() -> Peer {
        let mut config = editor::Config::default();
        config.p2p.enable = false;
        Peer::new(config, Duration::ZERO)
    }

    fn text(peer: &Peer) -> String {
        let obs = peer.observe();
        obs.doc(obs.focus).unwrap().text.to_string()
    }

    struct Script(Vec<Intent>);

    impl Driver for Script {
        fn next(&mut self, _: &Observation) -> Intent {
            if self.0.is_empty() {
                return Intent::Wait(Duration::from_secs(1));
            }
            self.0.remove(0)
        }
    }

    // The editor's hooks are global, so each process gets one editor.
    #[tokio::test(flavor = "multi_thread")]
    async fn acts_out_intents() {
        let mut peer = peer();
        let intents = [
            Intent::Create {
                path: "a.txt".into(),
                text: "hello world".into(),
            },
            Intent::Select {
                find: "world".into(),
                nth: 0,
            },
            Intent::Replace("there".into()),
            Intent::Type("!".into()),
            Intent::Select {
                find: "l".into(),
                nth: 1,
            },
            Intent::Collapse(Side::End),
            Intent::Delete,
            Intent::Paste("L".into()),
        ];
        for intent in intents {
            peer.perform(intent).await.unwrap();
        }
        assert_eq!(text(&peer), "heloL there!");
        peer.perform(Intent::Undo).await.unwrap();
        assert_eq!(text(&peer), "helo there!");

        let a = peer.observe().focus;
        let create = Intent::Create {
            path: "b.txt".into(),
            text: String::new(),
        };
        peer.perform(create).await.unwrap();
        let b = peer.observe().focus;
        peer.perform(Intent::Focus(a)).await.unwrap();
        assert_eq!(peer.observe().focus, a);
        peer.perform(Intent::Close(a)).await.unwrap();
        let obs = peer.observe();
        assert_eq!(obs.focus, b);
        assert_eq!(obs.docs.len(), 1);

        let missing = Intent::Select {
            find: "missing".into(),
            nth: 0,
        };
        let mut script = Script(vec![Intent::Share(b), missing.clone(), missing]);
        peer.run(&mut script, Duration::from_millis(50), Duration::ZERO)
            .await;
        let report = peer.report();
        assert_eq!(report.errors["p2p is disabled"], 1);
        assert_eq!(report.errors["not found"], 2);
        assert_eq!(report.interrupted.as_deref(), Some("Wait"));
        assert!(!report.in_session);
    }
}
