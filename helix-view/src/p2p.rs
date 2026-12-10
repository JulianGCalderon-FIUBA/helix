//! Glue between the editor and the helix-p2p session.

use std::{future::Future, iter, path::Path};

use anyhow::{ensure, Context, Result};
use helix_core::{diff::compare_ropes, ChangeSet, Rope, Selection, Transaction};
use helix_event::register_hook;
use helix_p2p::{
    net::{self, Channel, EndpointId, Service},
    session::{Event, Session, SessionTicket, Ticket, Transmit},
    wire::SharedId,
};
use tokio::sync::mpsc::{unbounded_channel, UnboundedReceiver, UnboundedSender};
use tokio_stream::{wrappers::UnboundedReceiverStream, StreamExt};

use crate::{
    align_view,
    document::SCRATCH_BUFFER_NAME,
    editor::Action,
    events::{DocumentDidChange, DocumentDidClose},
    Align, Document, DocumentId, Editor,
};

/// What happened to a shared buffer locally. The document hook can't reach
/// the session, so it queues these.
#[derive(Debug)]
pub enum LocalEvent {
    Change(SharedId, ChangeSet),
}

/// Something p2p needs the editor to handle.
#[derive(Debug)]
pub enum P2pEvent {
    Local(LocalEvent),
    Net(net::Event),
}

pub struct P2p {
    transport: Service,
    session: Option<Session>,
    incoming: UnboundedReceiverStream<net::Event>,
    local_events_tx: UnboundedSender<LocalEvent>,
    local_events: UnboundedReceiver<LocalEvent>,
    /// A peer to jump to once their document has loaded.
    pending_jump: Option<(SharedId, EndpointId)>,
}

impl P2p {
    pub fn new() -> Self {
        let (transport, incoming) = Service::new();
        let (local_events_tx, local_events) = unbounded_channel();
        Self {
            transport,
            session: None,
            incoming,
            local_events_tx,
            local_events,
            pending_jump: None,
        }
    }

    pub fn session(&self) -> Option<&Session> {
        self.session.as_ref()
    }

    pub(crate) async fn next_event(&mut self) -> P2pEvent {
        // Local edits come first, so that remote edits apply on top of them.
        tokio::select! {
            biased;
            Some(event) = self.local_events.recv() => P2pEvent::Local(event),
            Some(event) = self.incoming.next() => P2pEvent::Net(event),
            else => unreachable!("local event queue closed"),
        }
    }

    fn session_mut(&mut self) -> Option<&mut Session> {
        // Queued local edits may not have reached `wait_event` yet, but the
        // session must be up to date before taking any other input.
        while let Ok(event) = self.local_events.try_recv() {
            self.apply_local_event(event);
        }
        self.session.as_mut()
    }

    fn apply_local_event(&mut self, event: LocalEvent) {
        let Some(session) = &mut self.session else {
            return;
        };
        match event {
            LocalEvent::Change(id, changes) => session.local_change(id, &changes),
        }
    }

    fn transmit(&self, transmit: Transmit) {
        match transmit {
            Transmit::Subscribe(topic, bootstrap) => self.transport.subscribe(topic, bootstrap),
            Transmit::Unsubscribe(topic) => self.transport.unsubscribe(topic),
            Transmit::Send(channel, message) => self.transport.send(channel, message),
        }
    }
}

impl Default for P2p {
    fn default() -> Self {
        Self::new()
    }
}

pub fn register_hooks(p2p: &P2p) {
    // Stops syncing closed documents. This hook has the editor, so it doesn't
    // need to queue.
    register_hook!(move |event: &mut DocumentDidClose<'_>| {
        if let Some(id) = event.doc.shared {
            let _ = event.editor.with_session(|session| session.close(id));
        }
        Ok(())
    });

    // Queues local edits to shared buffers.
    let local_events = p2p.local_events_tx.clone();
    register_hook!(move |event: &mut DocumentDidChange<'_>| {
        // TODO: ghost transactions still change the buffer (#44).
        if event.ghost_transaction {
            return Ok(());
        }
        if let Some(id) = event.doc.shared {
            let _ = local_events.send(LocalEvent::Change(id, event.changes.clone()));
        }
        Ok(())
    });
}

impl Editor {
    fn p2p_mut(&mut self) -> Result<&mut P2p> {
        self.p2p.as_mut().context("p2p is disabled")
    }

    pub fn session(&self) -> Result<&Session> {
        let p2p = self.p2p.as_ref().context("p2p is disabled")?;
        p2p.session().context("not in a session")
    }

    /// Gives the session as input and afterwards drains the output queue.
    pub fn with_session<T>(&mut self, f: impl FnOnce(&mut Session) -> T) -> Result<T> {
        let session = self.p2p_mut()?.session_mut().context("not in a session")?;
        let result = f(session);
        self.drain_session_queue();
        Ok(result)
    }

    /// Sends the session's messages and applies its events. Runs after every
    /// input to the session.
    fn drain_session_queue(&mut self) {
        let Some(p2p) = &mut self.p2p else {
            return;
        };
        while let Some(transmit) = p2p.session.as_mut().and_then(Session::poll_transmit) {
            p2p.transmit(transmit);
        }
        let events: Vec<_> = iter::from_fn(|| p2p.session.as_mut()?.poll_event()).collect();
        for event in events {
            self.apply_session_event(event);
        }
    }

    pub fn handle_p2p_event(&mut self, event: P2pEvent) {
        match event {
            P2pEvent::Local(event) => self.handle_p2p_local_event(event),
            P2pEvent::Net(event) => self.handle_p2p_net_event(event),
        }
    }

    fn handle_p2p_local_event(&mut self, event: LocalEvent) {
        let Some(p2p) = &mut self.p2p else {
            return;
        };
        p2p.apply_local_event(event);
        self.drain_session_queue();
    }

    fn handle_p2p_net_event(&mut self, event: net::Event) {
        match event {
            net::Event::Joined(topic) => {
                if self.session().is_ok_and(|session| session.topic() == topic) {
                    log::info!("joined session {}", topic.fmt_short());
                    self.set_status("joined session");
                }
                let _ = self.with_session(|session| session.transport_joined(topic));
            }
            // Losing the session's topic loses the session.
            net::Event::Exit(Channel::Topic(topic))
                if self.session().is_ok_and(|session| session.topic() == topic) =>
            {
                let _ = self.leave_session();
                self.set_error("lost connection to the session");
            }
            net::Event::Received(channel, message) => {
                let _ = self.with_session(|session| session.receive(channel, &message));
            }
            // The session stops syncing whatever depended on the channel.
            net::Event::Exit(channel) => {
                let _ = self.with_session(|session| session.transport_exit(channel));
            }
        }
    }

    pub fn session_ticket(&mut self) -> Result<impl Future<Output = String> + 'static> {
        let name = self.config().p2p.name.clone();
        let p2p = self.p2p_mut()?;
        let session = p2p.session.get_or_insert_with(|| {
            let session = Session::create(p2p.transport.id(), name, rand::random());
            p2p.transport.subscribe(session.topic(), Vec::new());
            session
        });
        let topic = session.topic();
        let addr = p2p.transport.address();
        Ok(async move {
            let addr = addr.await;
            SessionTicket { topic, addr }.encode_string()
        })
    }

    pub fn join_session(&mut self, ticket: &str) -> Result<()> {
        let name = self.config().p2p.name.clone();
        let p2p = self.p2p_mut()?;
        ensure!(p2p.session.is_none(), "already in a session");
        let SessionTicket { topic, addr } = SessionTicket::decode_string(ticket)?;
        ensure!(
            addr.id != p2p.transport.id(),
            "cannot join your own session"
        );

        let bootstrap = addr.id;
        p2p.transport.add_address(addr);
        p2p.transport.subscribe(topic, vec![bootstrap]);
        let session = Session::join(p2p.transport.id(), name, topic, rand::random());
        p2p.session = Some(session);
        self.drain_session_queue();
        Ok(())
    }

    pub async fn close_p2p(&self) {
        if let Some(p2p) = &self.p2p {
            p2p.transport.close().await;
        }
    }

    pub fn leave_session(&mut self) -> Result<()> {
        let p2p = self.p2p_mut()?;
        let session = p2p.session.take().context("not in a session")?;
        for transmit in session.leave() {
            p2p.transmit(transmit);
        }
        p2p.transport.reset();

        for doc in self.documents_mut() {
            doc.shared = None;
        }
        Ok(())
    }

    pub fn sync_focus(&mut self) {
        if self.session().is_err() {
            return;
        }
        let (view, doc) = current_ref!(self);
        let focus = doc.shared.map(|id| {
            let selection = doc.selection(view.id);
            let cursor = selection.primary().cursor(doc.text().slice(..));
            (id, cursor, selection.clone())
        });
        let _ = self.with_session(|session| session.update_focus(focus));
    }

    pub fn is_remote(&self, doc: &Document) -> bool {
        self.remote_path(doc).is_some()
    }

    pub fn remote_full_name(&self, doc: &Document) -> String {
        let (owner, path) = self.remote_path(doc).expect("buffer is not remote");
        format!("{owner}:{}", path.display())
    }

    pub fn remote_base_name(&self, doc: &Document) -> String {
        let (owner, path) = self.remote_path(doc).expect("buffer is not remote");
        let name = path.file_name().map_or(path, Path::new);
        format!("{owner}:{}", name.display())
    }

    pub fn shared_full_name(&self, id: SharedId) -> Option<String> {
        let (owner, path) = self.shared_path(id)?;
        Some(format!("{owner}:{}", path.display()))
    }

    fn remote_path(&self, doc: &Document) -> Option<(String, &Path)> {
        let id = doc.shared?;
        if self.session().ok()?.owns(id) {
            return None;
        }
        self.shared_path(id)
    }

    fn shared_path(&self, id: SharedId) -> Option<(String, &Path)> {
        let session = self.session().ok()?;
        let meta = session.documents().get(&id)?;
        let path = meta.path.as_deref();
        Some((
            session.name(meta.owner),
            path.unwrap_or(Path::new(SCRATCH_BUFFER_NAME)),
        ))
    }

    pub fn shared_document(&self, id: SharedId) -> Option<&Document> {
        self.documents().find(|doc| doc.shared == Some(id))
    }

    pub fn share_document(&mut self, doc_id: DocumentId) -> Result<SharedId> {
        let doc = doc!(self, &doc_id);
        ensure!(doc.shared.is_none(), "buffer is already shared");

        let path = doc.path().map(|path| {
            let (workspace, _) = helix_loader::find_workspace();
            path.strip_prefix(&workspace).unwrap_or(path).to_path_buf()
        });
        let text = doc.text().clone();

        let id = self.with_session(|session| session.share(path, &text))?;
        doc_mut!(self, &doc_id).shared = Some(id);
        Ok(id)
    }

    pub fn unshare_document(&mut self, doc_id: DocumentId) -> Result<()> {
        let id = doc!(self, &doc_id).shared.context("buffer is not shared")?;
        self.with_session(|session| session.close(id))?;
        doc_mut!(self, &doc_id).shared = None;
        Ok(())
    }

    pub fn open_shared_document(&mut self, id: SharedId, action: Action) -> Result<()> {
        if let Some(doc_id) = self.shared_document(id).map(Document::id) {
            self.switch(doc_id, action);
            return Ok(());
        }

        self.with_session(|session| session.open(id))??;
        let session = self.session()?;
        let meta = &session.documents()[&id];
        let status = format!("opening {} from {}", meta.label(), session.name(meta.owner));
        let path = meta.path.clone();

        let doc_id = self.new_file(action);
        let loader = self.syn_loader.load();
        let doc = doc_mut!(self, &doc_id);
        doc.shared = Some(id);
        if let Some(language) = path.and_then(|path| loader.language_for_filename(&path)) {
            doc.set_language(Some(loader.language(language).config().clone()), &loader);
        }

        self.set_status(status);
        Ok(())
    }

    pub fn jump_to_peer(&mut self, peer: EndpointId, action: Action) -> Result<()> {
        let session = self.session()?;
        let (id, _) = session
            .peer_focus(peer)
            .with_context(|| format!("{} is not in a shared buffer", session.name(peer)))?;
        let opening = self.shared_document(id).is_none();
        self.open_shared_document(id, action)?;
        // An opening buffer is empty until its snapshot arrives.
        self.p2p_mut()?.pending_jump = opening.then_some((id, peer));
        if !opening {
            self.move_to_peer(peer);
        }
        Ok(())
    }

    /// Moves the cursor to the peer's, if the focused buffer is theirs.
    fn move_to_peer(&mut self, peer: EndpointId) {
        let Some((id, Some(pos))) = self.session().ok().and_then(|s| s.peer_focus(peer)) else {
            return;
        };
        let (view, doc) = current!(self);
        if doc.shared != Some(id) {
            return;
        }
        // The buffer may have drifted from the replica (#76).
        let pos = pos.min(doc.text().len_chars());
        doc.set_selection(view.id, Selection::point(pos));
        align_view(doc, view, Align::Center);
    }

    fn apply_session_event(&mut self, event: Event) {
        match event {
            Event::Changes { id, changes } => {
                let Some(doc_id) = self.shared_document(id).map(Document::id) else {
                    return;
                };
                let view_id = self.get_synced_view_id(doc_id);
                let doc = doc_mut!(self, &doc_id);

                let transaction = Transaction::change(doc.text(), changes.into_iter());

                // So that the hook doesn't send the remote edit back out as a local one.
                doc.shared = None;
                doc.apply(&transaction, view_id);
                doc.shared = Some(id);
            }
            Event::Reset { id, text } => {
                let Some(doc_id) = self.shared_document(id).map(Document::id) else {
                    return;
                };
                let view_id = self.get_synced_view_id(doc_id);
                let doc = doc_mut!(self, &doc_id);

                let text = Rope::from(text);
                let line = doc
                    .selection(view_id)
                    .primary()
                    .cursor_line(doc.text().slice(..));
                let pos = text.line_to_char(line.min(text.len_lines() - 1));
                let transaction =
                    compare_ropes(doc.text(), &text).with_selection(Selection::point(pos));

                // So that the hook doesn't send the remote edit back out as a local one.
                doc.shared = None;
                doc.apply(&transaction, view_id);
                doc.shared = Some(id);

                let pending = self
                    .p2p
                    .as_mut()
                    .and_then(|p2p| p2p.pending_jump.take_if(|(pending, _)| *pending == id));
                if let Some((_, peer)) = pending {
                    self.move_to_peer(peer);
                }
            }
            Event::Unshared { meta, reason } => {
                let Some(doc) = self.documents_mut().find(|doc| doc.shared == Some(meta.id)) else {
                    return;
                };
                doc.shared = None;
                self.set_status(format!("stopped syncing {}: {reason}", meta.label()));
            }
            Event::Joined { name } => self.set_status(format!("{name} joined")),
            Event::Left { name } => self.set_status(format!("{name} left")),
        }
    }
}
