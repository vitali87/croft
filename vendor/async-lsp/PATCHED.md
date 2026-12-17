# async-lsp 0.2.4, patched for croft

This is the crates.io release of [async-lsp](https://github.com/oxalica/async-lsp)
0.2.4, MIT OR Apache-2.0, with three changes. croft builds it from here through
[patch.crates-io] in its own `Cargo.toml`.

Its `Cargo.toml` is the published one without the example, test and bench
targets and the dev-dependencies, whose files are not copied here, and with
serde_json's `raw_value` feature on.

## The change: a message from the peer is parsed once

Published, `Message::read` decoded every incoming message as a
`RawMessage<Message>`: a `#[serde(flatten)]` over an `#[serde(untagged)]` enum.
For that shape serde buffers the whole message into its own private tree,
copies the tree for each variant it tries, and builds a `serde_json::Value` from
the copy, which the waiting request then converts into its own type. A reply was
three trees before anyone read it. For the semantic tokens of a 2 MB source file
from rust-analyzer that was about 90 MB, briefly, inside croft.

Now:

- `IncomingMessage` reads the message field by field, and `into_message` tells
  a request, a response and a notification apart as the untagged enum did: an
  id and a method make a request, an id alone a response, a method alone a
  notification, and a `null` id counts as none.
- A response's `result` stays the JSON text it arrived as (`Box<RawValue>`), and
  the request waiting for it decodes that text straight into its own result
  type. An absent result reads as `null`, as `unwrap_or_default` of an absent
  `Value` did.
- A response croft sends back is serialized into a `RawValue` when it is made.

Requests and notifications from the peer keep their `params` as a `Value`, as
published: that type is public (`AnyRequest`, `AnyNotification`).

## Second change: `AsyncFd::register_with_interest` for `tokio` >= 1.54

Tokio deprecated `AsyncFd::with_interest` as unsound due to missing I/O safety
guarantees (`tokio#8587` / RUSTSEC-2026-0386) and replaced it with
`unsafe fn AsyncFd::register_with_interest`. `PipeStdin::try_into_tokio` and
`PipeStdout::try_into_tokio` in `src/stdio.rs` now call
`AsyncFd::register_with_interest`, upholding the same lifetime fd invariant
already documented on `PipeStdin`/`PipeStdout`'s `IoSafe` impls, and `Cargo.toml`
requires `tokio >= 1.54.0`.

## Third change: automatic `$/cancelRequest` and `outgoing` cleanup on drop

Published, `MainLoop` assigned each outgoing request id inside the loop and kept
its response sender in `outgoing` until a response arrived with that id, so
dropping or timing out a `ServerSocket::request` / `ClientSocket::request`
future leaked the `outgoing` entry and left the peer computing the stale result.

Now `PeerSocket` assigns the monotonic `RequestId` up front via an
`Arc<AtomicI32>` and `PeerSocketRequestFuture`'s `Drop` impl sends
`MainLoopEvent::CancelOutgoing(id)` if the future is dropped before completing.
`MainLoop` removes `id` from `outgoing` and forwards a standard LSP
`$/cancelRequest` notification to the peer whenever an active entry was removed.

`cargo test -p async-lsp --lib` runs this crate's tests, the patch's among
them; croft's CI runs them beside its own.

Drop this copy, and the `[patch.crates-io]` entry, once upstream reads messages
without the buffering and supports request cancellation on drop.
