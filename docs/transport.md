# Frostlight stream transport

Frostlight keeps OpenSSH, one capture worker per mirror, H.264 Annex B and Opus stereo at 48 kHz. SSH preserves byte order in each direction. Scheduling can improve application queueing, but it cannot bypass bytes already in the SSH or TCP buffers.

## Negotiation and recovery

Both endpoints require FROST2. Install the viewer and host together. Launches go directly to the worker. The bridge rejects unversioned streaming requests before creating a worker. Existing Beam shortcut IDs remain valid.

The request prefixes the existing arguments with `wire2 view` or `wire2 control`. View disables remote input and resize on the host. A pinned request still starts with TARGET or CHOOSE. No launch is replayed for feature discovery. The greeting is one line.

```text
FROST2 width height inputAllowed pointsWide pointsHigh reserved
```

`inputAllowed` is 0 or 1 and `reserved` is 0. Pre-greeting errors use `FAIL2 code detail`. The host translates existing native error text at the boundary into `locked`, `asleep`, or `failed`. The viewer treats `locked` and `asleep` as transient for an established stream. A reconnect authenticates a new worker, reconfirms its greeting and starts with fresh frame, geometry, transfer and input state.

## Forward records

All integers are unsigned big endian. A 44-byte header precedes each payload.

| Offset | Bytes | Field |
|---:|---:|---|
| 0 | 4 | ASCII kind |
| 4 | 4 | Payload bytes in this chunk |
| 8 | 8 | Record ID |
| 16 | 8 | Media presentation time in host microseconds, or latest decode ACK turnaround on PNG2 |
| 24 | 8 | Capture geometry generation |
| 32 | 4 | Total record payload bytes |
| 36 | 4 | Chunk offset |
| 40 | 4 | Age in the writer queue when this chunk was selected, in microseconds |

VID2 carries one Annex B access unit up to 32,000,000 bytes. AUD2 carries one Opus packet up to 1,275 bytes. Its timestamp is the first sample's presentation time, with any offset within a capture buffer computed at 48 kHz. Each media type has an independent sequence starting at one. CUR2 carries remote bounds, cursor size, hotspot and RGBA pixels at twice the logical resolution. CLP2 and DRG2 carry typed clipboard or drag payloads up to 64 MiB. PNG2 echoes the ping ID. NAK2 and END2 are empty. ERR2 carries a typed terminal error. Unknown lowercase extensions are skippable in a single chunk. Other unknown types fail closed.

Chunks are 16 KiB except for the last. A receiver checks offsets, identity, metadata, lengths and per-kind limits before assembly. At most one video, one cursor and one bulk record can be in assembly concurrently. The host uses a 64,000,000-byte media budget and a separate single bulk transfer. Audio, pongs and rejection notices have priority. A waiting bulk chunk gets a turn after eight non-bulk chunks unless higher priority traffic is pending. Ordinary writes use a dedicated thread with a two-second socket write timeout. Short startup and terminal messages use one nonblocking send. A terminal notice may be lost on a busy socket. Local teardown never depends on its delivery.

## Reverse commands

The reverse side uses newline-delimited commands with a 512-byte line bound. Only X is followed by binary data in FROST2.

| Line | Meaning |
|---|---|
| `PING id` | Starts at one and increments every second, independent of video. The viewer disconnects after eight unanswered pings. |
| `A frameID decodeUs` | ACK after decode. The host checks FIFO frame identity before returning credit. |
| `I geometry command` | Existing input or control command using the last presented geometry. Stale presses and pointer moves are ignored. Releases and reset remain valid. |
| `X id total offset length` | Bounded paste chunk followed by length bytes. One assembly per worker. |
| `CANCEL id` | Discard incomplete paste. |
| `COMMIT id geometry` | Require full assembly, matching geometry, active controls and target focus before clipboard import. Recheck focus before sending paste. |

A separate worker prepares one paste at a time. Later typing waits behind its barrier. ACKs, pings and releases of already held controls can proceed. Focus reset cancels pending work except for an explicit file drop when the same window already has focus again. A separate bounded worker handles publication. Already running OS clipboard helpers can finish after disconnect. Queued and completed work is scoped to the old sender and cannot be replayed into the new session.

Capture keeps its generation through asynchronous encoding and idle refinement. Mapping updates wait for filter and configuration completion. Buffers with mismatched stream identity, dimensions or earlier timestamps are noninteractive until a valid frame is presented. Decoder input is bounded to four queued access units. The decoder preserves reference order and publishes only the latest decoded frame. Queue overflow fails the session rather than skipping arbitrary compressed frames.

## Measurements and checks

The launcher still reads the two-number .stats file. A sibling .media file contains per-session counts and timing counters, updated once per second and removed on exit. ACK turnaround uses the host clock from first chunk selection through receipt. The decode mean and maximum queue times use viewer-local intervals. Audio trim and starvation are in milliseconds. No clock synchronization or display scanout timing is inferred.

Use isolated build directories. On Linux set SDL_VIDEO_DRIVER=offscreen and SDL_AUDIO_DRIVER=dummy. Run the Rust tests on both systems. The delayed_paste_does_not_starve_feedback test uses a socket pair and fake clipboard, gates preparation on a ping, throttles 2 MiB of data and checks that ACKs and pings pass before commit and typing. The decode_both_formats test feeds a synthetic IDR through both readers.

For synthetic audio only, set FROSTLIGHT_PATTERN_AUDIO=1 in the isolated wire2 pattern worker environment. Set it in the benchmark viewer with SDL_AUDIO_DRIVER=dummy to exercise playout. The default pattern remains silent. No real screen or input is needed. These checks do not validate live ScreenCaptureKit resize behavior, audible quality or the effect of packet loss.
