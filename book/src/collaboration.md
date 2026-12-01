## Collaborative editing

> ⚠️ Collaborative editing is an alpha. Expect bugs, and keep your own copy of
> anything important.

Several people can edit the same buffers in real time, each in their own
Helix. There is no server: editors connect to each other directly, or through
a public relay when they can't.

- [Quick start](#quick-start)
- [Sessions](#sessions)
- [Sharing buffers](#sharing-buffers)
- [Peers](#peers)
- [Configuration](#configuration)
- [Privacy](#privacy)
- [Limitations](#limitations)

### Quick start

One person starts a session and shares a buffer:

1. Open a file and press `Space m n`. The session ticket is yanked to the
   clipboard.
2. Send the ticket to the others.
3. Press `Space m s` to share the buffer.

Everyone else joins and opens it:

1. Copy the ticket and press `Space m j`, or run `:session-join <ticket>`.
2. Press `Space m f` and pick the buffer.

### Sessions

A session is a group of editors that see each other's shared buffers. Anyone
in a session can hand out its ticket with `Space m n`, and anyone who has the
ticket can join.

`Space m i` shows how many peers and buffers the session has. `Space m q` leaves
it.

### Sharing buffers

`Space m s` shares the focused buffer. You are its owner: it stays shared
until you close it, run `Space m u`, or leave the session.

`Space m f` lists every buffer in the session. Opening one fetches its text
from its owner, and from then on every edit reaches everyone who has it open.
Remote buffers are named `owner:path`, where the path is relative to the
owner's workspace.

Only the owner's buffer is backed by a file. Others can save a copy with
`:write <path>`.

### Peers

Each peer's selections are drawn in their own colour. `Space m p` lists the
peers and the buffer each one is in. Picking one jumps to their cursor.

### Configuration

Peers see you by the name in [`[editor.p2p]`](./editor.md#editorp2p-section):

```toml
[editor.p2p]
name = "ada"
```

### Privacy

Editors talk over [iroh](https://www.iroh.computer/) connections, which are
encrypted end to end. When two editors can't reach each other directly, their
traffic goes through a public relay run by iroh, which can't read it. Nothing
is stored outside the editors.

The ticket is the only key to a session: anyone with it can join and open
every shared buffer.

### Limitations

- Undo also undoes other people's edits.
- Remote buffers get syntax highlighting, but no language server.
- Peers who lose their connection must join again.

Known bugs are tracked in the
[issues](https://github.com/JulianGCalderon-FIUBA/helix/issues).
