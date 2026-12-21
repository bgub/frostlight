# Adaptive video on the Mac

FROST2 uses the same controller for screen, window and synthetic pattern streams. It starts at the requested bitrate and 60 fps. The first matched ACK activates feedback. No viewer, protocol or saved setting changes are needed.

[The writer](../crates/frostlight-mac/src/host/output.rs) records the full encoded payload size and time spent waiting for the first chunk. It measures elapsed time from selecting that chunk to the matching in-order ACK, and clamps reported decode duration to that interval. Subtracting decode time leaves serialization, transport, queueing and ACK handling. This cannot isolate network RTT.

## Decisions

[Rate.h](../crates/frostlight-mac/mac/Rate.h) evaluates at least four samples over at least half a second. It drops the largest value independently from each mean to tolerate an isolated keyframe or pause. A gap over two seconds clears partial measurements and the delay baseline.

- Cadence targets 90% decoder utilization and 95% of the four-credit ACK capacity, bounded to 10–60 fps. Decreases of up to two fps are ignored. Increases are limited to five fps per window.
- A frame's byte budget uses the current bitrate and the slower of planned cadence and observed ACK cadence. This gives sparse desktop changes room. A typical frame above 125% of budget triggers a bitrate cut.
- Above half budget, a cut also occurs if at least a third of samples wait 20 ms in the writer or exceed the minimum residual delay by over 20 ms. The minimum ages upward by 2 ms per second. A consistently slow start also qualifies when mean ACK takes at least 200 ms and typical frames exceed twice the configured ceiling's bytes per planned frame.
- A cut takes the integer target to 75%, down to 2 Mbps or the user's lower ceiling. Two consecutive windows below 20% delayed samples and at most 110% of budget restore 1 Mbps plus one per 12 Mbps of configured ceiling, capped at that ceiling.

[Video.m](../crates/frostlight-mac/mac/Video.m) applies bitrate on the encoder thread. Live capture keeps one replaceable pending surface with its geometry stamp. A timer submits the last change even if capture stops producing frames. Pacing adds at most one nominal period before scheduling, up to 100 ms, plus any scheduler or slot wait. Pattern motion follows wall time and skips missed ticks. No encoded reference frame is discarded. VideoToolbox controls average bitrate, so instantaneous bursts and actual frame rates outside the target range remain possible.

## Offline checks

Run on macOS from the project root.

```sh
stage=$(mktemp -d)
clang -std=c11 -Wall -Wextra -Werror tests/rate.c -o "$stage/rate" && "$stage/rate"
CARGO_TARGET_DIR="$stage/target" cargo test --locked --offline
tests/check-bridge
```

[Deterministic tests](../tests/rate.c) check every integer ceiling from 1 to 100 Mbps. At 8 Mbps, 30 ms decode and 45 ms ACK yield 30 fps at 8 Mbps. With 300 kB frames arriving every 300 ms, 500 ms ACK and 90 ms decode, four samples yield 10 fps and 6 Mbps. Twenty yield 10 fps and 2 Mbps. Clean samples restore 60 fps and 8 Mbps. These are controller targets under synthetic feedback. Actual image quality, throughput and audio gaps need separate end-to-end measurements.

## Severe motion overload

The host compares frame sizes with 80 ms of the requested bitrate, with a 48 kB minimum threshold. At 8 Mbps this threshold is 80 kB. A window with trimmed mean ACK of at least 150 ms, mean payload above threshold and frame period below 650 ms steps down one level. Three consecutive ACKs taking at least 250 ms each, no more than 650 ms apart, with payloads greater than half threshold go straight to the strongest filter. This handles a group of large frames released together behind a stalled keyframe. Small frames behind one large keyframe do not qualify.

VideoToolbox scales moving images to half or quarter size on each axis, then back to the original dimensions before encoding. This trades fine motion detail for smaller bursts. It keeps the same H.264 stream, keyframe policy, aspect, logical and encoded dimensions, geometry stamps and pointer mapping. The workspace uses an intermediate surface and a pool of full-size outputs. A transfer failure falls back to the original. Six consecutive healthy windows restore one step when mean ACK is under 80 ms, typical payload below half threshold and there is no congestion or excess byte pressure.

Live capture checks for adjacent source timestamps under 50 ms apart before coalescing. Sparse changes bypass the filter. After filtered motion the host retains one original and retries on a 50 ms timer until encoder output reaches the first native refresh timestamp. This also covers a dropped submission. It never waits for a slot on that timer. A pending sample cancels the retry and a newer generation invalidates old timers. Three further opportunistic refinements may follow. The synthetic pattern keeps moving and uses wall-clock ticks throughout.

See the [transport decision](protocol-assessment.md) for startup and audio limitations.
