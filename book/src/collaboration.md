## Collaborative editing

> ⚠️ This is an alpha. Expect bugs, and keep a copy of anything important.

You can edit the same buffers with other people, each in your own Helix.
There's no server, editors connect to each other directly.

### Getting started

To start a session, open a file, press `Space m n` and send the ticket to the
others. Then press `Space m s` to share the buffer.

To join, copy the ticket and press `Space m j`, or run
`:session-join <ticket>`. Then press `Space m f` to open a shared buffer.

### Usage

Anyone in the session can share a buffer with `Space m s`. It stays shared
until its owner closes it, runs `Space m u` or leaves.

Remote buffers are named `owner:path`. Only the owner's copy is a file, but
you can save your own with `:write <path>`.

Each peer's selection has its own colour. `Space m p` jumps to a peer's
cursor.

`Space m i` shows the session status, and `Space m q` leaves it.

To change the name others see:

```toml
[editor.p2p]
name = "ada"
```

### Privacy

Anyone with the ticket can join and open every shared buffer, so only send it
to people you trust.

Connections use [iroh](https://www.iroh.computer/) and are encrypted end to
end. If two editors can't connect directly, they go through one of iroh's
public relays, which can't read the traffic.

### Limitations

- Undo also undoes other people's edits.
- Remote buffers don't get a language server.
- If you lose your connection, you have to join again.

See the [issues](https://github.com/JulianGCalderon-FIUBA/helix/issues) for
known bugs.
