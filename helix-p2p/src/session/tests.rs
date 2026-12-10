use std::collections::HashSet;

use helix_core::Transaction;
use iroh::SecretKey;

use super::*;

const SESSION: TopicId = TopicId::from_bytes([1; 32]);

struct PeerTransport {
    id: EndpointId,
    topics: HashSet<TopicId>,
    joining: HashSet<TopicId>,
}

impl PeerTransport {
    fn apply(&mut self, transmit: Transmit) {
        match transmit {
            Transmit::Subscribe(topic, bootstrap) if bootstrap.is_empty() => {
                self.topics.insert(topic);
            }
            Transmit::Subscribe(topic, _) => {
                self.joining.insert(topic);
            }
            Transmit::Unsubscribe(topic) => {
                self.topics.remove(&topic);
                self.joining.remove(&topic);
            }
            Transmit::Send(..) => unreachable!("the network delivers sends"),
        }
    }

    fn listens(&self, channel: Channel) -> bool {
        match channel {
            Channel::Topic(topic) => self.topics.contains(&topic),
            Channel::Peer(id) => self.id == id,
        }
    }
}

struct Peer {
    session: Session,
    transport: PeerTransport,
    buffers: HashMap<SharedId, Rope>,
    unshared: Vec<(SharedId, String)>,
}

impl Peer {
    fn share(&mut self, text: &str) -> SharedId {
        let text = Rope::from(text);
        let id = self.session.share(None, &text);
        self.buffers.insert(id, text);
        id
    }

    fn open(&mut self, id: SharedId) {
        self.session.open(id).unwrap();
        self.buffers.insert(id, Rope::new());
    }

    fn insert(&mut self, id: SharedId, pos: usize, text: &str) {
        let buffer = self.buffers.get_mut(&id).unwrap();
        let transaction = Transaction::change(buffer, [(pos, pos, Some(text.into()))].into_iter());
        transaction.apply(buffer);
        self.session.local_change(id, transaction.changes());
    }

    fn focus(&mut self, id: SharedId, pos: usize) {
        let focus = (id, pos, Selection::point(pos));
        self.session.update_focus(Some(focus));
    }

    fn text(&self, id: SharedId) -> String {
        self.buffers[&id].to_string()
    }

    fn handle_events(&mut self) {
        while let Some(event) = self.session.poll_event() {
            match event {
                Event::Changes { id, changes } => {
                    let buffer = self.buffers.get_mut(&id).unwrap();
                    Transaction::change(buffer, changes.into_iter()).apply(buffer);
                }
                Event::Reset { id, text } => {
                    self.buffers.insert(id, Rope::from(text));
                }
                Event::Unshared { meta, reason } => self.unshared.push((meta.id, reason)),
                Event::Joined { .. } | Event::Left { .. } => {}
            }
        }
    }
}

#[derive(Default)]
struct Network {
    // A list for consistent delivery order
    peers: Vec<Peer>,
}

impl Network {
    fn join(&mut self) -> EndpointId {
        let id = SecretKey::generate().public();
        let session = Session::join(id, None, SESSION, rand::random());
        self.peers.push(Peer {
            session,
            transport: PeerTransport {
                id,
                topics: HashSet::from([SESSION]),
                joining: HashSet::new(),
            },
            buffers: HashMap::new(),
            unshared: Vec::new(),
        });
        id
    }

    /// Removes the peer and delivers the messages it sends while leaving.
    fn leave(&mut self, id: EndpointId) {
        let index = self
            .peers
            .iter()
            .position(|peer| peer.transport.id == id)
            .expect("peer should have joined");
        let peer = self.peers.remove(index);
        for transmit in peer.session.leave() {
            self.deliver(id, transmit);
        }
    }

    fn peer(&mut self, id: EndpointId) -> &mut Peer {
        self.peers
            .iter_mut()
            .find(|peer| peer.transport.id == id)
            .expect("peer should have joined")
    }

    /// Joining a swarm takes longer than delivering messages.
    fn flush(&mut self) {
        loop {
            self.deliver_all();
            let mut joined = false;
            for peer in &mut self.peers {
                for topic in std::mem::take(&mut peer.transport.joining) {
                    peer.transport.topics.insert(topic);
                    peer.session.transport_joined(topic);
                    joined = true;
                }
            }
            if !joined {
                return;
            }
        }
    }

    fn deliver_all(&mut self) {
        loop {
            let mut transmits = Vec::new();
            for peer in &mut self.peers {
                peer.handle_events();
                while let Some(transmit) = peer.session.poll_transmit() {
                    transmits.push((peer.transport.id, transmit));
                }
            }
            if transmits.is_empty() {
                return;
            }
            for (from, transmit) in transmits {
                self.deliver(from, transmit);
            }
        }
    }

    fn deliver(&mut self, from: EndpointId, transmit: Transmit) {
        let Transmit::Send(channel, message) = transmit else {
            self.peer(from).transport.apply(transmit);
            return;
        };
        let arrives_on = match channel {
            Channel::Peer(_) => Channel::Peer(from),
            channel => channel,
        };
        for peer in &mut self.peers {
            if peer.transport.id != from && peer.transport.listens(channel) {
                peer.session.receive(arrives_on, &message);
            }
        }
    }
}

#[test]
fn shared_documents_are_announced() {
    let mut net = Network::default();
    let owner = net.join();
    let guest = net.join();

    let id = net.peer(owner).share("hello");
    net.flush();

    assert_eq!(net.peer(guest).session.documents()[&id].owner, owner);
}

#[test]
fn late_joiner_learns_shared_documents() {
    let mut net = Network::default();
    let owner = net.join();
    let id = net.peer(owner).share("hello");
    net.flush();

    let guest = net.join();
    net.flush();

    assert!(net.peer(guest).session.documents().contains_key(&id));
}

#[test]
fn opening_fetches_the_owner_text() {
    let mut net = Network::default();
    let owner = net.join();
    let guest = net.join();
    let id = net.peer(owner).share("hello");
    net.flush();

    net.peer(guest).open(id);
    net.flush();

    assert_eq!(net.peer(guest).text(id), "hello");
}

#[test]
fn opening_an_unknown_document_fails() {
    let mut net = Network::default();
    let guest = net.join();
    let id = SharedId::from(TopicId::from_bytes([0; 32]));
    assert!(net.peer(guest).session.open(id).is_err());
}

#[test]
fn edits_reach_every_peer() {
    let mut net = Network::default();
    let owner = net.join();
    let guests = [net.join(), net.join()];
    let id = net.peer(owner).share("hello");
    net.flush();
    for guest in guests {
        net.peer(guest).open(id);
    }
    net.flush();

    net.peer(owner).insert(id, 5, " world");
    net.flush();
    net.peer(guests[0]).insert(id, 0, ">");
    net.flush();

    for peer in &net.peers {
        assert_eq!(peer.text(id), ">hello world");
    }
}

#[test]
fn concurrent_edits_converge() {
    let mut net = Network::default();
    let owner = net.join();
    let guests = [net.join(), net.join()];
    let id = net.peer(owner).share("abc");
    net.flush();
    for guest in guests {
        net.peer(guest).open(id);
    }
    net.flush();

    net.peer(owner).insert(id, 1, "X");
    net.peer(guests[0]).insert(id, 1, "Y");
    net.peer(guests[1]).insert(id, 1, "Z");
    net.flush();

    let text = net.peer(owner).text(id);
    assert_eq!(text.len(), 6);
    for peer in &net.peers {
        assert_eq!(peer.text(id), text);
    }
}

#[test]
fn edits_while_opening_are_not_lost() {
    let mut net = Network::default();
    let owner = net.join();
    let guest = net.join();
    let id = net.peer(owner).share("hello");
    net.flush();

    // The owner edits before the guest subscribes,
    // so only the snapshot can carry the edit.
    net.peer(guest).open(id);
    net.peer(owner).insert(id, 5, "!");
    net.flush();

    assert_eq!(net.peer(guest).text(id), "hello!");
}

#[test]
fn edits_while_joining_are_not_lost() {
    let mut net = Network::default();
    let owner = net.join();
    let guest = net.join();
    let id = net.peer(owner).share("hello");
    net.flush();

    // The guest misses this edit, so only the snapshot can carry it.
    net.peer(guest).open(id);
    net.deliver_all();
    net.peer(owner).insert(id, 5, "!");
    net.flush();

    assert_eq!(net.peer(guest).text(id), "hello!");
}

#[test]
fn guest_edits_while_opening_are_discarded() {
    let mut net = Network::default();
    let owner = net.join();
    let guest = net.join();
    let id = net.peer(owner).share("hello");
    net.flush();

    // The snapshot overwrites the edit, so it must not reach the owner either.
    net.peer(guest).open(id);
    net.peer(guest).insert(id, 0, "x");
    net.flush();

    assert_eq!(net.peer(guest).text(id), "hello");
    assert_eq!(net.peer(owner).text(id), "hello");
}

#[test]
fn closing_an_owned_document_unshares_it() {
    let mut net = Network::default();
    let owner = net.join();
    let guest = net.join();
    let id = net.peer(owner).share("hello");
    net.flush();
    net.peer(guest).open(id);
    net.flush();

    net.peer(owner).session.close(id);
    net.flush();

    assert!(net.peer(owner).session.documents().is_empty());
    assert!(net.peer(guest).session.documents().is_empty());
    assert!(net.peer(owner).unshared.is_empty());
    assert_eq!(net.peer(guest).unshared, [(id, "owner unshared".into())]);
}

#[test]
fn closing_an_opened_document_keeps_it_shared() {
    let mut net = Network::default();
    let owner = net.join();
    let guest = net.join();
    let id = net.peer(owner).share("hello");
    net.flush();
    net.peer(guest).open(id);
    net.flush();

    net.peer(guest).session.close(id);
    net.peer(owner).insert(id, 0, ">");
    net.flush();

    assert!(net.peer(guest).session.documents().contains_key(&id));
    assert_eq!(net.peer(guest).text(id), "hello");
    assert!(net.peer(owner).unshared.is_empty());
}

#[test]
fn unsharing_while_opening_reports_once() {
    let mut net = Network::default();
    let owner = net.join();
    let guest = net.join();
    let id = net.peer(owner).share("hello");
    net.flush();

    // The guest is notified twice that the document no longer exists,
    // but it reports it only once.
    net.peer(owner).session.close(id);
    net.peer(guest).open(id);
    net.flush();

    assert_eq!(net.peer(guest).unshared, [(id, "owner unshared".into())]);
}

#[test]
fn losing_the_owner_while_opening_unshares() {
    let mut net = Network::default();
    let owner = net.join();
    let guest = net.join();
    let id = net.peer(owner).share("hello");
    net.flush();

    net.peer(guest).open(id);
    net.peer(guest).session.transport_exit(Channel::Peer(owner));
    net.flush();

    assert_eq!(
        net.peer(guest).unshared,
        [(id, "lost connection to owner".into())]
    );
}

#[test]
fn losing_the_owner_after_opening_is_harmless() {
    let mut net = Network::default();
    let owner = net.join();
    let guest = net.join();
    let id = net.peer(owner).share("hello");
    net.flush();

    net.peer(guest).open(id);
    net.flush();
    net.peer(guest).session.transport_exit(Channel::Peer(owner));
    net.flush();

    assert!(net.peer(guest).unshared.is_empty());
}

#[test]
fn losing_a_document_swarm_unshares_it() {
    let mut net = Network::default();
    let owner = net.join();
    let guest = net.join();
    let id = net.peer(owner).share("hello");
    net.flush();
    net.peer(guest).open(id);
    net.flush();

    net.peer(guest)
        .session
        .transport_exit(Channel::Topic(id.topic()));
    net.flush();

    assert_eq!(net.peer(guest).unshared, [(id, "lost connection".into())]);
}

#[test]
fn failing_to_join_a_document_swarm_unshares_it() {
    let mut net = Network::default();
    let owner = net.join();
    let guest = net.join();
    let id = net.peer(owner).share("hello");
    net.flush();

    net.peer(guest).open(id);
    net.deliver_all();
    net.peer(guest)
        .session
        .transport_exit(Channel::Topic(id.topic()));
    net.deliver_all();

    assert_eq!(net.peer(guest).unshared, [(id, "lost connection".into())]);
}

#[test]
fn leaving_unshares_owned_documents() {
    let mut net = Network::default();
    let owner = net.join();
    let guest = net.join();
    let id = net.peer(owner).share("hello");
    net.flush();
    net.peer(guest).open(id);
    net.flush();

    net.leave(owner);
    net.flush();

    assert_eq!(net.peer(guest).unshared, [(id, "owner unshared".into())]);
    assert!(net.peer(guest).session.documents().is_empty());
}

#[test]
fn malformed_messages_are_dropped() {
    let mut net = Network::default();
    let owner = net.join();
    let guest = net.join();
    let id = net.peer(owner).share("hello");
    net.flush();
    net.peer(guest).open(id);
    net.flush();

    for channel in [
        Channel::Topic(SESSION),
        Channel::Topic(id.topic()),
        Channel::Peer(owner),
    ] {
        net.peer(guest).session.receive(channel, b"garbage");
    }
    net.flush();

    assert_eq!(net.peer(guest).text(id), "hello");
    assert!(net.peer(guest).unshared.is_empty());
}

#[test]
fn opening_into_a_new_buffer_fetches_the_owner_text() {
    let mut net = Network::default();
    let owner = net.join();
    let guest = net.join();
    let id = net.peer(owner).share("hello");
    net.flush();

    // Opens a shared document should discard previous changes
    // and keep the owner text.
    net.peer(guest).open(id);
    net.peer(guest).buffers.insert(id, Rope::from("\n"));
    net.flush();

    assert_eq!(net.peer(guest).text(id), "hello");
}

#[test]
fn focus_follows_edits() {
    let mut net = Network::default();
    let owner = net.join();
    let guest = net.join();
    let id = net.peer(owner).share("hello");
    net.flush();
    net.peer(guest).open(id);
    net.flush();

    net.peer(owner).focus(id, 2);
    net.peer(guest).insert(id, 0, "> ");
    net.flush();

    assert_eq!(
        net.peer(guest).session.peer_focus(owner),
        Some((id, Some(4)))
    );
}

#[test]
fn late_joiner_learns_focus() {
    let mut net = Network::default();
    let owner = net.join();
    let id = net.peer(owner).share("hello");
    net.peer(owner).focus(id, 2);
    net.flush();

    let guest = net.join();
    net.flush();

    assert_eq!(net.peer(guest).session.peer_focus(owner), Some((id, None)));
}

#[test]
fn focus_is_not_sent_while_opening() {
    let mut net = Network::default();
    let owner = net.join();
    let guest = net.join();
    let id = net.peer(owner).share("hello");
    net.flush();

    net.peer(guest).open(id);
    net.peer(guest).focus(id, 2);
    net.flush();
    assert_eq!(net.peer(owner).session.peer_focus(guest), None);

    net.peer(guest).focus(id, 2);
    net.flush();
    assert_eq!(
        net.peer(owner).session.peer_focus(guest),
        Some((id, Some(2)))
    );
}

#[test]
fn leaving_a_shared_buffer_clears_focus() {
    let mut net = Network::default();
    let owner = net.join();
    let guest = net.join();
    let id = net.peer(owner).share("hello");
    net.peer(owner).focus(id, 2);
    net.flush();

    net.peer(owner).session.update_focus(None);
    net.flush();

    assert_eq!(net.peer(guest).session.peer_focus(owner), None);
}

#[test]
fn leaving_the_session_clears_focus() {
    let mut net = Network::default();
    let owner = net.join();
    let guest = net.join();
    let id = net.peer(owner).share("hello");
    net.peer(owner).focus(id, 2);
    net.flush();

    net.leave(owner);
    net.flush();

    assert_eq!(net.peer(guest).session.peer_focus(owner), None);
}

#[test]
fn selections_follow_edits() {
    let mut net = Network::default();
    let owner = net.join();
    let guest = net.join();
    let id = net.peer(owner).share("hello world");
    net.flush();
    net.peer(guest).open(id);
    net.flush();

    let ranges = [Range::new(0, 5), Range::new(6, 11)];
    let selection = Selection::new(ranges.into_iter().collect(), 0);
    net.peer(owner)
        .session
        .update_focus(Some((id, 4, selection)));
    net.peer(guest).insert(id, 0, "> ");
    net.flush();

    let ranges = [Range::new(2, 7), Range::new(8, 13)];
    assert_eq!(
        net.peer(guest).session.peer_selections(id),
        [(owner, Selection::new(ranges.into_iter().collect(), 0))]
    );
}

#[test]
fn opening_shows_existing_selections() {
    let mut net = Network::default();
    let owner = net.join();
    let guest = net.join();
    let id = net.peer(owner).share("hello");
    net.peer(owner).focus(id, 2);
    net.flush();

    net.peer(guest).open(id);
    net.flush();

    assert_eq!(
        net.peer(guest).session.peer_selections(id),
        [(owner, Selection::point(2))]
    );
}
