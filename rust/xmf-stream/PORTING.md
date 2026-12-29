# Porting notes

Replaces `libxmf/XmfBipBuffer.c`, `libxmf/XmfNamedPipe.c`, and the buffer and pipe sides of `libxmf/XmfMkvWriter.c`.

## API mapping

| C | Rust |
|---|---|
| `XmfBipBuffer_New` / `_Free` | `BipBuffer::new` / dropping the last clone |
| `XmfBipBuffer_Grow`, `_Clear`, `_UsedSize`, `_BufferSize` | `grow`, `clear`, `len`, `capacity` |
| `XmfBipBuffer_Read`, `_Write` | `read`, `write` |
| `XmfBipBuffer_GetSignaledState`, `_SetSignaledState` | `is_signaled`, `set_signaled` |
| `XmfBipBuffer_ReadTryReserve`, `_ReadReserve`, `_ReadCommit` | `peek_block`, `peek_exact`, `consume`. The `_into` versions reuse the memory of the caller |
| `XmfBipBuffer_WriteTryReserve`, `_WriteReserve`, `_WriteCommit` | `contiguous_space`, `grow`, `write_all`, on a block owned by the caller |
| `XmfMkvWriter_Write` with a `XmfBipBuffer` | `BufferWriter` (`Write`), or `BipBuffer::write_all` |
| `XmfMkvStream.Read` (.NET) | `BufferReader` (`Read`) |
| `XmfMkvWriter_GetPosition`, `_SetPosition` | Not ported: the muxer counts the bytes it writes |
| `XmfNamedPipe_Create`, `_Accept` | `NamedPipeListener::bind`, `accept` |
| `XmfNamedPipe_Open` | `NamedPipe::connect`, or `connect_duplex` to also write on Windows |
| `XmfNamedPipe_Read`, `_Write`, `_Close` | `Read` and `Write` of `NamedPipe`, dropping it |
| `XmfMkvWriter_Write` with a `XmfNamedPipe` | `NamedPipe` (`Write`) |

## Deliberate differences

- **Thread safety.** The C code has none. Here every method is atomic, and the memory lives until the last handle is
  dropped. This has a cost when only one thread uses the buffer: about 10 ns for each call that moves bytes. The length,
  the capacity, the signaled state and reading from an empty buffer take no lock.
- **Signaled state.** `XmfBipBuffer_SetSignaledState` ignores its argument and always stores `true`, so the state never
  goes back to `false`. Here it is `true` when there is something to read. `set_signaled` can only add to that, so that
  resetting the state cannot hide data that arrived in the meantime.
- **Split free space.** `XmfMkvWriter_Write` could store only part of an element, and fail, when the free space was
  large enough but not contiguous. `write_all` moves the content to the start instead. It never stores part of its data.
- **Growth of `write_all`.** The capacity is multiplied by at least 1.5, instead of growing by a page and copying the
  whole backlog for every 4 KiB written while the reader is stalled.
- **Huge sizes.** Requests that cannot be allocated fail with `OutOfMemory`, and leave the buffer unchanged.
- **Empty writes.** `write(&[])` returns 0 on a full buffer. The C code returned -1.
- **`peek_exact`** joins the two blocks at the same capacity. `XmfBipBuffer_ReadReserve` grew the buffer each time, even
  if there was always room. `peek_exact(0)` returns `None` like the C code, but has no other effect.

Named pipes:

- **Access.** Only the current user can connect. The C code gave everyone read access on Windows, and followed the umask
  on Unix.
- **Path on Unix.** Sockets are in `/tmp/.xmf-<user ID>/`, which must be a private directory of the user, instead of
  directly in `/tmp`. Both ends check it, so C and Rust programs cannot connect to each other there.
- **Remote clients** are rejected on Windows.
- **Names in use.** `bind` fails if there is already a listener. The C code joined the existing pipe on Windows, even one
  from another user, and took over the socket on Unix. A socket left by a killed process is still replaced on Unix.
- **Identity of the client.** The server can identify a Windows client, but not act on its behalf.
- **Names** cannot contain `/` or `\`, nor end with a dot or a space. On Windows, they could lead to an ordinary file or to another pipe.
- **Early clients.** On Windows, `XmfNamedPipe_Accept` failed if the client had connected before the call. It is
  accepted, as on Unix.
- **Several clients.** On Windows, `XmfNamedPipe_Accept` returned the listener itself, so each client needed its own
  `XmfNamedPipe_Create`. `accept` returns a separate connection on every platform, and can be called again.
- **Busy listener.** On Windows, one client can connect ahead of `accept`, and `connect` waits up to two seconds for its
  turn. The C code failed at once. On Unix, clients are queued.
- **Waiting.** `accept` waits for a client on every platform. On Unix, the C code failed at once if there was none.
- **Long names** fail. The C code truncated the socket path on Unix, but not the path that it deleted.
- **`max_clients`** goes from 1 to 255. It was the length of the connection queue on Unix, and is ignored there. On
  Windows, 254 or more means no limit, because the listener always keeps one more instance to hold the name.
- **End of stream** is a read of 0 bytes, even if the other end left data unread. On Windows, the C code returned -1.
- **Cleanup.** The socket is deleted when the listener is dropped.

### Access for other users

There is no option for it, because nothing needs it yet. A player running as another user would need:

- On Windows, one more entry in the access list, in `Acl::with_full_access` (`src/named_pipe/win32.rs`). It should be for
  this user only, with `FILE_GENERIC_READ`, which does not allow creating instances of the pipe.
- On Unix, another directory with a group, and the matching rule in `check_private` (`src/named_pipe/unix.rs`).

## Preserved quirks

- Capacities are `size + size % 4096`, not rounded up to a page: `new(4095)` gives 8190 bytes.
- `write` grows only when the data is larger than the capacity, whatever the buffer already contains. Otherwise it
  stores what fits in the bip buffer layout, which may be less than the free space.
- `consume` never goes past the first contiguous block.
- Pipe paths on Windows.
- `NamedPipe::connect` opens the pipe for reading only on Windows.

## Verification

`cargo test`, with `XMF_REFERENCE_LIBRARY` set to the path of a native library to run the tests of
`tests/it/reference.rs`. Without it they return early and show as passed.

## Unsafe code

Only `src/named_pipe/win32.rs`, to create named pipes and their access list, and to wait for clients. `interprocess` 2
needs Rust 1.75 and `miow` 0.6.1 needs 1.77, while the workspace supports 1.74. On Unix, `rustix` locks files and gives
the user ID.
