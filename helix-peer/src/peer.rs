//! A headless editor that acts out intents.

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
use tokio::time::timeout;

use crate::random::Random;

#[derive(Debug, Clone, PartialEq)]
pub enum Intent {
    Host,
    Join(String),
    Leave,
    Create { path: PathBuf, text: String },
    Share,
    Unshare,
    Open(SharedId),
    Close(DocumentId),
    Focus(DocumentId),
    Select { from: usize, to: usize },
    Type(String),
    Delete,
    Paste(String),
    Undo,
    Wait(Duration),
}

pub struct State {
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

impl State {
    pub fn doc(&self, id: DocumentId) -> Option<&Doc> {
        self.docs.iter().find(|doc| doc.id == id)
    }

    pub fn owns(&self, id: SharedId) -> bool {
        self.shared
            .iter()
            .any(|shared| shared.id == id && shared.owned)
    }
}

#[derive(Serialize)]
pub struct Report {
    name: Option<String>,
    in_session: bool,
    errors: BTreeMap<String, usize>,
    docs: Vec<DocReport>,
}

#[derive(Serialize)]
struct DocReport {
    id: String,
    hash: String,
    matches_replica: bool,
}

pub struct Peer {
    editor: Editor,
    compositor: Compositor,
    jobs: Jobs,
    typing: Duration,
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
            errors: BTreeMap::new(),
        }
    }

    /// Acts until `duration` is up, then waits `quiet` for edits to settle.
    pub async fn run(&mut self, driver: &mut Random, duration: Duration, quiet: Duration) {
        let act = async {
            loop {
                let intent = driver.next(&self.state());
                log::info!("{intent:?}");
                if let Err(err) = self.perform(intent).await {
                    log::warn!("{err:#}");
                    *self.errors.entry(format!("{err:#}")).or_default() += 1;
                }
            }
        };
        timeout(duration, act).await.ok();
        self.idle(quiet).await;
    }

    pub fn state(&self) -> State {
        let session = self.editor.session().ok();
        State {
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

    /// Waits up to `wait` for the others to leave first, and then gives the
    /// network a moment to tell them before the process exits.
    pub async fn leave(&mut self, wait: Duration) {
        let alone = async {
            while self
                .editor
                .session()
                .is_ok_and(|session| !session.peers().is_empty())
            {
                self.handle_event().await;
            }
        };
        timeout(wait, alone).await.ok();
        if self.editor.leave_session().is_ok() {
            self.idle(Duration::from_secs(1)).await;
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
                    hash: format!("{:016x}", hasher.finish()),
                    matches_replica: replica.as_ref() == Some(&text),
                })
            })
            .collect();
        Report {
            name: self.editor.config().p2p.name.clone(),
            in_session: session.is_some(),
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
            Intent::Join(ticket) => self.editor.join_session(&ticket)?.await?,
            Intent::Leave => self.editor.leave_session()?,
            Intent::Create { path, text } => {
                self.editor.new_file(Action::Replace);
                let doc = doc_mut!(self.editor);
                doc.set_path(Some(&path));
                let len = doc.text().len_chars();
                self.change(0, len, Some(&text), Selection::point(0));
            }
            Intent::Share => drop(self.editor.share_document(doc!(self.editor).id())?),
            Intent::Unshare => self.editor.unshare_document(doc!(self.editor).id())?,
            Intent::Open(id) => self.editor.open_shared_document(id, Action::Replace)?,
            Intent::Close(id) => self
                .editor
                .close_document(id, true)
                .map_err(|_| anyhow!("no such buffer"))?,
            Intent::Focus(id) => {
                self.editor.document(id).context("no such buffer")?;
                self.editor.switch(id, Action::Replace);
            }
            Intent::Select { from, to } => {
                let (view, doc) = current!(self.editor);
                ensure!(from < to && to <= doc.text().len_chars(), "out of bounds");
                doc.set_selection(view.id, Selection::single(from, to));
            }
            Intent::Type(text) => self.type_out(&text).await,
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
        let handle = async {
            loop {
                self.handle_event().await;
            }
        };
        timeout(duration, handle).await.ok();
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
                EditorEvent::Redraw => self.render(),
                // A redraw requested before the idle timer fires only happens here.
                EditorEvent::IdleTimer => {
                    self.editor.clear_idle_timer();
                    if self.editor.needs_redraw {
                        self.render();
                    }
                }
                _ => {}
            },
        }
    }

    /// hx shares where its cursor is when it renders.
    fn render(&mut self) {
        self.editor.needs_redraw = false;
        helix_event::start_frame();
        self.editor.sync_focus();
    }
}
