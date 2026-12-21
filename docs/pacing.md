# FROST2 upload pacing

The Linux [sender](../crates/frostlight-linux/src/viewer/outbound.rs) sends the first clipboard or file chunk immediately. Each further 16 KiB chunk waits at least 4 ms after the previous write completes, limiting sustained payload to about 33 Mbit/s. A stalled writer earns no burst credit. The final chunk needs no extra wait before commit.

The existing one-second heartbeat measures round-trip time. Idle samples update a baseline with 25% weight on the newest sample. Until the first idle sample, the baseline is 20 ms. During upload, a pong more than 25 ms above baseline doubles the gap up to 64 ms. Below 10 ms of excess delay it shrinks by a quarter toward 4 ms. The gap carries across transfers in a session. These are initial tuning choices. A slow return path can also raise RTT.

The writer releases the queue lock while waiting. Deadlines and notifications let heartbeats, frame ACKs, mute changes and releases of already held keys or buttons proceed between chunks. New typing, including its matching releases, waits for commit. Losing focus cancels the transfer and drops queued typing. When SDL already reports focus back on the same viewer, an explicit file drop can finish. The viewer still releases held controls and discards queued typing and clipboard pastes. A write already inside the socket and bytes queued downstream cannot be preempted.

## Local Linux comparison

Run on a quiet Linux host with the project dependencies installed.

```sh
cargo test --locked viewer::outbound::
cargo test --locked compare_upload_pacing -- --ignored --nocapture
```

The [comparison](../crates/frostlight-linux/src/viewer/outbound/pacing_tests.rs) runs the production sender twice over a Unix socket pair, first with the gap set to zero in the test and then with the default policy. Each run transfers 8 MiB of synthetic bytes. The receiver waits 2 ms per chunk and enqueues a timestamped ACK every fourth chunk through chunk 448, leaving room to drain all 112 before commit. Timing starts at ACK submission and ends when the receiver parses it, including kernel buffering. The test verifies payload, offsets, ACK order, commit and subsequent key down/up. It runs separately because timing depends on host scheduling and socket buffers.

Three consecutive pairs on Linux gave these results.

| Trial | Unpaced ACK p95 | Paced ACK p95 | Unpaced transfer | Paced transfer |
| --- | ---: | ---: | ---: | ---: |
| 1 | 21.799 ms | 2.185 ms | 1.118 s | 2.139 s |
| 2 | 21.523 ms | 0.341 ms | 1.112 s | 2.153 s |
| 3 | 21.481 ms | 0.371 ms | 1.111 s | 2.134 s |
| Median | 21.523 ms | 0.371 ms | 1.112 s | 2.139 s |

The local result measures the cost of filling the sender's socket queue. SSH, network congestion, media traffic, real clipboard contents and visible input response were outside this test. The comparison exercises the initial cap. Separate tests cover latency backoff and recovery, heartbeat and control progress during a forced wait, and cancellation.

## Production sender over SSH

Four alternating pairs from Linux to macOS reduced median trial ACK p95 from **415.7 to 38.2 ms** and control p95 from **415.7 to 38.2 ms**. Median time to confirmed receipt increased from **0.985 to 2.221 s** for 8 MiB. All eight transfers passed the byte and ordering checks.

Run the [opt-in test](../crates/frostlight-linux/src/viewer/outbound/pacing_tests/ssh.rs) from an isolated Linux checkout with a trusted SSH alias and Python 3 on the destination. The remote run transfers 64 MiB. With the variable unset, it runs one pair using a local Python process for a smoke test.

```sh
FROSTLIGHT_PACING_HOST=studio cargo test --locked compare_ssh_pacing -- --ignored --nocapture
```

Each trial uses the production Linux sender and a fresh SSH connection with multiplexing, forwarding and compression disabled. The Python sink runs in memory. It checks each 16 KiB chunk's ID, offset, length and synthetic bytes. It echoes non-bulk lines, including commit only after receiving all 8 MiB. No Frostlight host, clipboard access, file contents, device input or media stream is involved.

Timing starts just before queuing the paste, after the sink greeting, initial ping echo and clipboard capability line. It ends on receipt of the commit echo on Linux. The test feeds ordered ping echoes back to the sender for normal heartbeat and pacing feedback. The unpaced case sets only the test sender's chunk gap to zero.

Every 16 ms the test attempts one frame ACK and one alternating mute control until commit confirmation. Each latency spans submission to receipt of its echo on the Linux monotonic clock. The test drains late echoes, checks consecutive ACK IDs and alternating control values, and requires commit before the queued key press and release, in that order. A final marker follows all probes. ACKs may overtake controls by design.

| Round | Mode in run order | Probe pairs | Skipped slots | ACK p95 (ms) | Control p95 (ms) | Receipt (s) |
| --- | --- | ---: | ---: | ---: | ---: | ---: |
| 1 | Unpaced | 33 | 18 | 370.529 | 370.533 | 0.823 |
| 1 | Paced | 134 | 0 | 47.466 | 47.487 | 2.169 |
| 2 | Paced | 141 | 0 | 30.290 | 30.286 | 2.272 |
| 2 | Unpaced | 42 | 12 | 318.938 | 318.953 | 0.870 |
| 3 | Unpaced | 40 | 28 | 460.888 | 460.903 | 1.100 |
| 3 | Paced | 133 | 0 | 32.445 | 32.536 | 2.150 |
| 4 | Paced | 143 | 0 | 43.898 | 43.913 | 2.315 |
| 4 | Unpaced | 49 | 121 | 1026.237 | 1026.256 | 2.727 |

The test skips a slot when twelve probe pairs are outstanding to stay below the sender's bounded ACK queue. Unpaced runs skipped 179 slots across 164 submitted pairs. Paced runs submitted 551 pairs with zero skipped slots. Skipped slots contribute no latency sample. Percentiles use nearest rank within each trial, then the summary takes the median of the four trial values per mode. These are SSH echo round trips on one link. The test excludes application work, display latency and competition from downstream media.
