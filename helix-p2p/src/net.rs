//! A topic based transport layer that moves opaque bytes between peers.
//! It knows nothing about collaboration.

use std::{collections::HashMap, fmt, future::Future, time::Duration};

use anyhow::{anyhow, Result};
use bytes::Bytes;
use iroh::{
    address_lookup::memory::MemoryLookup,
    endpoint::{presets, Connection},
    protocol::{AcceptError, ProtocolHandler, Router},
    Endpoint, SecretKey,
};
pub use iroh::{EndpointAddr, EndpointId};
pub use iroh_gossip::TopicId;
use iroh_gossip::{
    api::{ApiError, Event as GossipEvent, GossipSender, GossipTopic},
    Gossip, ALPN,
};
use n0_future::{stream, time::timeout, StreamExt};
use tokio::sync::{
    mpsc::{unbounded_channel, UnboundedReceiver, UnboundedSender},
    oneshot,
};
use tokio_stream::{wrappers::UnboundedReceiverStream, StreamMap};

const MAX_MESSAGE_SIZE: usize = 16 * 1024 * 1024;

const PEER_ALPN: &[u8] = b"helix/peer/0";

const JOIN_TIMEOUT: Duration = Duration::from_secs(20);

/// Where messages go to and come from.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Channel {
    /// A gossip swarm.
    Topic(TopicId),
    /// A direct connection to a single peer.
    Peer(EndpointId),
}

impl fmt::Display for Channel {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Channel::Topic(topic) => write!(f, "topic {}", topic.fmt_short()),
            Channel::Peer(peer) => write!(f, "peer {}", peer.fmt_short()),
        }
    }
}

/// What the service tells the editor.
#[derive(Debug)]
pub enum Event {
    Received(Channel, Bytes),
    Exit(Channel),
}

/// What the editor asks to the service.
#[derive(Debug)]
enum Request {
    Address(oneshot::Sender<EndpointAddr>),
    AddAddress(EndpointAddr),
    Subscribe(TopicId, Vec<EndpointId>, oneshot::Sender<Result<()>>),
    Unsubscribe(TopicId),
    Send(Channel, Bytes),
    Reset,
    Close(oneshot::Sender<()>),
}

#[derive(Clone)]
pub struct Service {
    id: EndpointId,
    requests: UnboundedSender<Request>,
}

impl Service {
    pub fn new() -> (Self, UnboundedReceiverStream<Event>) {
        let (events_tx, events_rx) = unbounded_channel();
        let (requests_tx, requests_rx) = unbounded_channel();

        let secret_key = SecretKey::generate();
        let id = secret_key.public();

        tokio::spawn(async move {
            Actor::bind(secret_key, events_tx)
                .await
                .run(requests_rx)
                .await;
        });

        let service = Service {
            id,
            requests: requests_tx,
        };
        (service, UnboundedReceiverStream::new(events_rx))
    }

    pub fn id(&self) -> EndpointId {
        self.id
    }

    pub fn address(&self) -> impl Future<Output = EndpointAddr> + 'static {
        let (tx, rx) = oneshot::channel();
        self.request(Request::Address(tx));
        async move { rx.await.expect("actor should reply") }
    }

    /// Lets us reach a peer we haven't met through gossip.
    pub fn add_address(&self, addr: EndpointAddr) {
        self.request(Request::AddAddress(addr));
    }

    /// The request is sent right away, so the future can be dropped.
    pub fn subscribe(
        &self,
        topic: TopicId,
        bootstrap: Vec<EndpointId>,
    ) -> impl Future<Output = Result<()>> + 'static {
        let (tx, rx) = oneshot::channel();
        self.request(Request::Subscribe(topic, bootstrap, tx));
        // The join is cancelled if we leave the topic first.
        async move { rx.await.unwrap_or_else(|_| Err(anyhow!("cancelled"))) }
    }

    pub fn reset(&self) {
        self.request(Request::Reset);
    }

    pub fn unsubscribe(&self, topic: TopicId) {
        self.request(Request::Unsubscribe(topic));
    }

    pub fn send(&self, channel: Channel, message: Bytes) {
        self.request(Request::Send(channel, message));
    }

    pub fn close(&self) -> impl Future<Output = ()> + 'static {
        let (tx, rx) = oneshot::channel();
        self.request(Request::Close(tx));
        async move { rx.await.expect("actor should reply") }
    }

    fn request(&self, request: Request) {
        self.requests
            .send(request)
            .expect("internal actor should be running");
    }
}

type Events = stream::Boxed<Option<Result<GossipEvent, ApiError>>>;
type PeerMessages = stream::Boxed<Result<Bytes>>;
type Join = stream::Boxed<(Result<GossipTopic>, oneshot::Sender<Result<()>>)>;
type Connect = stream::Boxed<Result<Connection>>;

struct Actor {
    endpoint: Endpoint,
    router: Router,
    gossip: Gossip,
    /// Addresses we were given.
    addresses: MemoryLookup,
    events: UnboundedSender<Event>,
    senders: HashMap<Channel, GossipSender>,
    receivers: StreamMap<Channel, Events>,
    joins: StreamMap<TopicId, Join>,
    /// Messages to send once joined or connected.
    queued: HashMap<Channel, Vec<Bytes>>,
    /// Connections that peers opened to us.
    incoming: UnboundedReceiver<Connection>,
    peers: HashMap<EndpointId, Connection>,
    connects: StreamMap<EndpointId, Connect>,
    peer_messages: StreamMap<EndpointId, PeerMessages>,
}

impl Actor {
    async fn bind(secret_key: SecretKey, events: UnboundedSender<Event>) -> Self {
        let endpoint = Endpoint::builder(presets::N0)
            .secret_key(secret_key)
            .bind()
            .await
            .expect("failed to bind the endpoint");
        endpoint.online().await;
        log::info!("listening as {}", endpoint.id().fmt_short());

        let gossip = Gossip::builder()
            .max_message_size(MAX_MESSAGE_SIZE)
            .spawn(endpoint.clone());
        let (incoming_tx, incoming) = unbounded_channel();
        let router = Router::builder(endpoint.clone())
            .accept(ALPN, gossip.clone())
            .accept(
                PEER_ALPN,
                PeerProtocol {
                    connections: incoming_tx,
                },
            )
            .spawn();

        let addresses = MemoryLookup::new();
        endpoint
            .address_lookup()
            .expect("endpoint should be open")
            .add(addresses.clone());

        Self {
            endpoint,
            gossip,
            router,
            addresses,
            events,
            senders: HashMap::new(),
            receivers: StreamMap::new(),
            joins: StreamMap::new(),
            queued: HashMap::new(),
            incoming,
            peers: HashMap::new(),
            connects: StreamMap::new(),
            peer_messages: StreamMap::new(),
        }
    }

    async fn run(mut self, mut requests: UnboundedReceiver<Request>) {
        loop {
            tokio::select! {
                request = requests.recv() => {
                    // If every service handle is gone, we exit.
                    let Some(request) = request else {
                        break;
                    };
                    self.handle(request).await;
                }
                Some((channel, event)) = self.receivers.next() => self.on_event(channel, event),
                Some((topic, (result, chan))) = self.joins.next() => {
                    self.on_join(topic, result, chan).await
                }
                Some(connection) = self.incoming.recv() => self.add_peer(connection),
                Some((peer, result)) = self.connects.next() => {
                    self.on_connect(peer, result).await
                }
                Some((peer, message)) = self.peer_messages.next() => {
                    self.on_peer_message(peer, message)
                }
            }
        }
    }

    async fn handle(&mut self, request: Request) {
        match request {
            Request::Address(chan) => {
                let _ = chan.send(self.endpoint.addr());
            }
            Request::AddAddress(addr) => self.addresses.add_endpoint_info(addr),
            Request::Subscribe(topic, bootstrap, chan) => self.subscribe(topic, bootstrap, chan),
            Request::Unsubscribe(topic) => self.unsubscribe(topic),
            Request::Send(channel, message) => self.send(channel, message).await,
            Request::Reset => self.reset(),
            Request::Close(chan) => {
                self.reset();
                if let Err(err) = self.router.shutdown().await {
                    log::error!("failed to close: {err:#}");
                }
                let _ = chan.send(());
            }
        }
    }

    /// Joins in the background, so that the actor keeps handling requests.
    fn subscribe(
        &mut self,
        topic: TopicId,
        bootstrap: Vec<EndpointId>,
        chan: oneshot::Sender<Result<()>>,
    ) {
        log::info!("subscribing to topic {}", topic.fmt_short());
        let join = join(self.gossip.clone(), topic, bootstrap);
        let join = stream::once_future(async move { (join.await, chan) }).boxed();
        self.joins.insert(topic, join);
        self.queued.insert(Channel::Topic(topic), Vec::new());
    }

    async fn on_join(
        &mut self,
        topic: TopicId,
        result: Result<GossipTopic>,
        chan: oneshot::Sender<Result<()>>,
    ) {
        let channel = Channel::Topic(topic);
        let queued = self.queued.remove(&channel).unwrap_or_default();
        match result {
            Ok(subscription) => {
                log::info!("subscribed to {channel}");
                self.add_subscription(channel, subscription);
                for message in queued {
                    self.send(channel, message).await;
                }
                let _ = chan.send(Ok(()));
            }
            Err(err) => {
                self.exit(channel, format!("failed to subscribe: {err:#}"));
                let _ = chan.send(Err(err));
            }
        }
    }

    fn add_subscription(&mut self, channel: Channel, subscription: GossipTopic) {
        let (sender, receiver) = subscription.split();
        let events = receiver.map(Some).chain(stream::once(None)).boxed();
        self.senders.insert(channel, sender);
        self.receivers.insert(channel, events);
    }

    fn unsubscribe(&mut self, topic: TopicId) {
        let channel = Channel::Topic(topic);
        self.senders.remove(&channel);
        self.receivers.remove(&channel);
        self.joins.remove(&topic);
        self.queued.remove(&channel);
        log::info!("unsubscribed from {channel}");
    }

    async fn send(&mut self, channel: Channel, message: Bytes) {
        if let Some(queued) = self.queued.get_mut(&channel) {
            queued.push(message);
            return;
        }
        match channel {
            Channel::Topic(_) => {
                if let Err(err) = self.broadcast(channel, message).await {
                    log::warn!("failed to broadcast: {err:#}")
                }
            }
            Channel::Peer(peer) => match self.peers.get(&peer) {
                Some(connection) => {
                    if let Err(err) = send_to_peer(connection, message).await {
                        self.exit(channel, format!("failed to send: {err:#}"));
                    }
                }
                None => {
                    self.connect(peer);
                    self.queued.insert(channel, vec![message]);
                }
            },
        }
    }

    /// Connects in the background, so that the actor keeps handling requests.
    fn connect(&mut self, peer: EndpointId) {
        let endpoint = self.endpoint.clone();
        let connect = async move { Ok(endpoint.connect(peer, PEER_ALPN).await?) };
        self.connects
            .insert(peer, stream::once_future(connect).boxed());
    }

    async fn on_connect(&mut self, peer: EndpointId, result: Result<Connection>) {
        let channel = Channel::Peer(peer);
        let queued = self.queued.remove(&channel).unwrap_or_default();
        match result {
            Ok(connection) => {
                self.add_peer(connection);
                for message in queued {
                    self.send(channel, message).await;
                }
            }
            Err(err) => self.exit(channel, format!("failed to connect: {err:#}")),
        }
    }

    fn add_peer(&mut self, connection: Connection) {
        let peer = connection.remote_id();
        log::info!("connected to peer {}", peer.fmt_short());
        // Each message comes in its own stream, so it needs no framing.
        let messages = stream::unfold(connection.clone(), |connection| async move {
            Some((receive_from_peer(&connection).await, connection))
        })
        .boxed();
        self.peers.insert(peer, connection);
        self.peer_messages.insert(peer, messages);
    }

    fn disconnect(&mut self, peer: EndpointId) {
        self.peers.remove(&peer);
        self.connects.remove(&peer);
        self.queued.remove(&Channel::Peer(peer));
        self.peer_messages.remove(&peer);
        log::info!("disconnected from peer {}", peer.fmt_short());
    }

    async fn broadcast(&mut self, channel: Channel, message: Bytes) -> Result<()> {
        let Some(sender) = self.senders.get(&channel) else {
            return Ok(());
        };

        log::trace!("broadcasting {} bytes to {channel}", message.len());
        sender.broadcast(message).await?;
        Ok(())
    }

    fn reset(&mut self) {
        self.senders.clear();
        self.receivers.clear();
        self.joins.clear();
        self.queued.clear();
        self.peers.clear();
        self.connects.clear();
        self.peer_messages.clear();
        log::info!("left every topic and peer");
    }

    fn on_event(&mut self, channel: Channel, event: Option<Result<GossipEvent, ApiError>>) {
        match event {
            Some(Ok(GossipEvent::NeighborUp(id))) => {
                log::debug!("connected to {} in {channel}", id.fmt_short());
            }
            Some(Ok(GossipEvent::NeighborDown(id))) => {
                log::debug!("disconnected from {} in {channel}", id.fmt_short());
            }
            Some(Ok(GossipEvent::Received(message))) => {
                log::trace!(
                    "received {} bytes from {} in {channel}",
                    message.content.len(),
                    message.delivered_from.fmt_short()
                );
                let _ = self.events.send(Event::Received(channel, message.content));
            }
            Some(Ok(GossipEvent::Lagged)) => self.exit(channel, "fell behind".into()),
            Some(Err(err)) => self.exit(channel, format!("gossip failed: {err:#}")),
            None => self.exit(channel, "gossip stream ended".into()),
        }
    }

    fn on_peer_message(&mut self, peer: EndpointId, message: Result<Bytes>) {
        match message {
            Ok(message) => {
                log::trace!("received {} bytes from {}", message.len(), peer.fmt_short());
                let _ = self
                    .events
                    .send(Event::Received(Channel::Peer(peer), message));
            }
            Err(err) => self.exit(Channel::Peer(peer), format!("connection lost: {err:#}")),
        }
    }

    fn exit(&mut self, channel: Channel, reason: String) {
        log::error!("lost {channel}: {reason}");
        self.close(channel);
    }

    fn close(&mut self, channel: Channel) {
        match channel {
            Channel::Topic(topic) => self.unsubscribe(topic),
            Channel::Peer(peer) => self.disconnect(peer),
        }
        let _ = self.events.send(Event::Exit(channel));
    }
}

async fn join(gossip: Gossip, topic: TopicId, bootstrap: Vec<EndpointId>) -> Result<GossipTopic> {
    if bootstrap.is_empty() {
        return Ok(gossip.subscribe(topic, bootstrap).await?);
    }
    let joined = gossip.subscribe_and_join(topic, bootstrap);
    let result = timeout(JOIN_TIMEOUT, joined).await;
    Ok(result.map_err(|_| anyhow!("no peer answered"))??)
}

async fn send_to_peer(connection: &Connection, message: Bytes) -> Result<()> {
    let peer = connection.remote_id();
    log::trace!("sending {} bytes to {}", message.len(), peer.fmt_short());
    let mut send = connection.open_uni().await?;
    send.write_all(&message).await?;
    send.finish()?;
    Ok(())
}

async fn receive_from_peer(connection: &Connection) -> Result<Bytes> {
    let mut recv = connection.accept_uni().await?;
    Ok(recv.read_to_end(MAX_MESSAGE_SIZE).await?.into())
}

/// Hands the connections that peers open to us to the actor.
#[derive(Debug, Clone)]
struct PeerProtocol {
    connections: UnboundedSender<Connection>,
}

impl ProtocolHandler for PeerProtocol {
    async fn accept(&self, connection: Connection) -> Result<(), AcceptError> {
        // The actor keeps the connection open after we return.
        let _ = self.connections.send(connection);
        Ok(())
    }
}
