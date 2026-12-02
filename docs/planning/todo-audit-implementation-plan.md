# TODO audit implementation plan

Baseline: [main at f9a8bb35cf](https://github.com/Gourav1100/openps-rs/tree/f9a8bb35cff8b6175d96d7ad4cad249df34f36d5). Scope: all 26 GitHub issues with the title prefix `[TODO audit]`, #34 through #59, open on 28 November 2026. The earlier cross-platform backlog has its own plan. The source issues import historical observations. A source inspection identifies where to work; a reproducible test or device observation establishes whether a behavior needs to change.

## Delivery order

| Work package | Issue order | Integration boundary |
|---|---|---|
| 1. Establish connection and registration | #36 → #43 · #45 → #42 · #37 → #41 | Land registration parsing separately from network behavior. Implement ID waiting and the pre-stream control event channel together or in immediately adjacent changes so users can answer a PIN while startup is paused. Use one total deadline when combining init, version negotiation and control retries. |
| 2. Make session exits predictable | #38 → #39 → #40 · #49 → #46 | List which handshake phases can perform a clean disconnect. Reuse the same teardown for user cancellation, network failure and sleep. Verify that a best-effort cleanup cannot change which reason the UI shows or cause an unwanted reconnect. |
| 3. Improve discovery and link observability | #44, #47, #51 → #50 → #55 → #48 | The custom bitrate form and redacted diagnostics can ship independently. Ship cancellable Auto probing separately from adaptation. Obtain a trustworthy loss signal and run both congestion experiments before selecting new bitrate defaults. |
| 4. Qualify decoder and controller behavior | #34, #35, #59 → #58 | Start collecting consented hardware observations while protocol work proceeds. Use #58 as the shared hardware record. Profile changes, recovery timing and haptic classification each require their own verdict. |
| 5. Review transport and certificate handling | #52 and #53 → #57 · #54 and #56 independent | Review inbound and outbound state separately. Agree on packet layout and position ownership before microphone transport. Certificate recovery can be reviewed independently using local certificates. |
| 6. Deliver microphone support | #57, followed by the relevant #46 and #58 lifecycle checks | Stage audio capture/encoding, authenticated transport and user controls in that order. Expose the feature on a platform after all three work together in a packaged client. |

Each issue below has a proposed implementation boundary and a completion test. File paths are relative to the repository root. New files are marked **proposed**. A single implementation PR can cover tightly coupled issues, but its description should provide a separate result for each issue. For device-dependent defaults, merge instrumentation or a replay test first and record the decision after a representative run.

## Issue-by-issue work

### [#34 Capture and implement adaptive-stream profile switching](https://github.com/Gourav1100/openps-rs/issues/34)

**Current implementation and files.** `crates/openps-stream/src/video.rs` carries the adaptive index through assembly. `crates/openps-core/src/capture.rs` records it. `crates/openps-video/src/pipeline.rs` currently configures from the first advertised resolution with a usable header.

1. Update the capture summary to record the advertised profile list, index transition, dimensions and presence of in-band parameter sets. Obtain an actual switch during a bandwidth transition on an owned console. Compare the observed indices with the profile list before choosing a mapping.
2. If the capture shows in-band parameter sets already trigger the right decoder transition, retain that path. Otherwise retain the negotiated profile table per session in the pipeline, select a valid header on transition, and resume at a decodable picture. Clear the selection on reconnect. Ignore unusable indices safely and use existing keyframe recovery.
3. Extend `crates/openps-video/tests/pipeline.rs` and `crates/openps-video/tests/capture_analysis.rs` with no switch, switch down/up, missing header, unknown index and repeated index. Record first good frame after the switch and number of decoder rebuilds. Two historical index-zero captures leave the mapping unresolved.

### [#35 Evaluate IDR retry timing from loss/recovery captures](https://github.com/Gourav1100/openps-rs/issues/35)

**Current implementation and files.** `KEYFRAME_REQUEST_INTERVAL` in `crates/openps-video/src/pipeline.rs` limits requests to one per 500 ms. A shorter interval could shorten blackout or add traffic while the console is producing an IDR.

1. Record loss detection, each request, first received IDR, and first displayed good frame. Compare 500 ms with an experimental 200 ms setting on identical replay schedules and repeated console runs. Record request count, recovery time distribution, burst bytes and repeated stalls.
2. Keep the experiment in the test harness. Change the production constant or bounded retry policy only when recovery improves without causing additional stalls. Preserve immediate recovery on a valid keyframe and reset pending requests on session change.
3. Extend `crates/openps-video/tests/pipeline.rs` around interval boundaries, repeated corruption and a prompt IDR. Record the hardware decision alongside #34. A reasoned decision to retain 500 ms satisfies this investigation.

### [#36 Validate registration keys and preserve colon-containing header values](https://github.com/Gourav1100/openps-rs/issues/36)

**Current implementation and files.** `crates/openps-rp/src/regist.rs` splits decrypted registration fields on every colon and constructs `Registered` from strings. The RP-Key and device MAC have fixed decoded lengths.

1. Split once at the first delimiter, trim the protocol whitespace and keep the rest of the value. Parse the RP-Key as exactly 16 bytes of hex and the MAC as exactly six bytes in the accepted wire representation. Preserve the independent registration-key field and its existing encoding.
2. Reject malformed success responses before pairing state or secrets are written. Trace `crates/openps-core/src/core.rs` and `crates/openps-core/src/store.rs` to ensure a rejected re-pair preserves any previous valid record. Give the field name in errors and omit the value.
3. Extend `crates/openps-rp/tests/flow.rs` and `crates/openps-core/tests/core.rs`. Cover colon-containing nicknames, mixed-case valid hex, missing fields, odd length, nonhex and wrong decoded lengths. Verify a rejected response produces no paired event or partial save.

### [#37 Wait for a real session ID and fail explicitly on timeout](https://github.com/Gourav1100/openps-rs/issues/37)

**Current implementation and files.** `RealBackend::open_control` in `crates/openps-core/src/backend.rs` supplies a generated fallback after three seconds. `ControlSession::wait_for_session_id` in `crates/openps-rp/src/client.rs` answers keepalives and buffers other messages while waiting.

1. Remove the fallback producer and thread a deadline and cancellation signal into the ID wait. Use the issue's proposed ten-second budget. Drain buffered frames first, keep handling keepalives, and reject an empty or invalid ID. Give timeout, cancellation and EOF separate outcomes.
2. Split control establishment from waiting when implementing #41 so the UI can receive PIN requests during the wait. Only open the streaming handshake once the console supplies the ID. Bound pending messages and discard old attempt state on disconnect.
3. Extend `crates/openps-rp/tests/flow.rs` with a delayed ID, fragmented ID, keepalive and deadline expiry. In `crates/openps-core/tests/tester_core.rs` assert cancellation returns promptly, no streaming link starts on failure and a fresh attempt can connect.

### [#38 Buffer early STREAM_INFO and acknowledge repeated handshake messages](https://github.com/Gourav1100/openps-rs/issues/38)

**Current implementation and files.** `crates/openps-takion/src/handshake.rs` has explicit `AwaitBang`, `AwaitStreamInfo`, `AwaitStreamInfoAck` and `AwaitOackAck` states. Message handling depends on the current state.

1. Write a transition table for first delivery, early delivery and replay of each legal handshake message. Store at most one bounded, validated early STREAM_INFO per attempt. Consume it only after prerequisites are satisfied. Define how conflicting early info is handled.
2. Factor ACK generation from state advancement. Re-ack recognized duplicates in the permitted states with the correct sequence identity. Repeated input must not reinstall keys, allocate a second decoder, restart the deadline or announce the session twice. Reset pending info on retries.
3. Extend `crates/openps-takion/tests/handshake.rs` with permutations of BANG, STREAM_INFO and lost ACKs using the fake peer. Compare ACK sequences, state, completion count and bounded memory. Verify late traffic from an abandoned attempt cannot finish the next one.

### [#39 Send best-effort DISCONNECT on abnormal session exits](https://github.com/Gourav1100/openps-rs/issues/39)

**Current implementation and files.** `crates/openps-session/src/runner.rs` owns terminal exits across network test, handshake and streaming. `crates/openps-stream/src/stream.rs` already builds a disconnect for an established stream.

1. Map each exit to the protocol state still available. Reuse the existing disconnect builder whenever the session has enough negotiated state and a usable transport. During a partial handshake send only a valid message for the reached phase. Before that point, release local resources immediately.
2. Centralize best-effort send in one teardown path. Bound its cost, send at most once and keep the original terminal reason even if the final send fails. End reader/command processing and release session ownership before allowing reconnect.
3. Extend `crates/openps-session/tests/session.rs` with user cancellation at multiple phases, idle timeout, closed peer, failed send and normal close. Count final datagrams and terminal notices. On a console compare immediate reconnect after an interrupted session with the clean-disconnect baseline.

### [#40 Handle server shutdown as informational without automatic retry](https://github.com/Gourav1100/openps-rs/issues/40)

**Current implementation and files.** `crates/openps-core/src/core.rs` uses `needs_default_bitrate` for early terminations. Console shutdown needs explicit classification through the runner and UI.

1. Identify the shutdown reason at the first boundary where it is unambiguous. Carry it as a typed terminal reason through `crates/openps-session/src/runner.rs` and `crates/openps-core/src/events.rs`. If only text exists, centralize matching for the verified console wording.
2. Use the classification in retry policy before changing the per-console Auto fallback state. In `dist/app.js` show a normal disconnect with a shutdown explanation. Preserve failures for unknown error reasons.
3. Test shutdown before and after the early-close threshold, explicit disconnect, and a genuine early network error in `crates/openps-core/tests/tester_core.rs`. Verify shutdown emits one notice, starts zero retries and leaves Auto available on the next connection.

### [#41 Implement login PIN/passcode and blocked-content user flows](https://github.com/Gourav1100/openps-rs/issues/41)

**Current implementation and files.** `crates/openps-rp/src/ctrl.rs` decodes control events and `crates/openps-core/src/control.rs` already handles `ControlCommand::Pin`. Startup currently waits inside the backend, before the ordinary streaming UI can answer.

1. Build on #37. Surface PIN requested, PIN rejected, waiting for ID, content blocked and content resumed as attempt-scoped events. Allow PIN input while the established control channel is still waiting for the session ID. Restart the bounded ID wait after a successful submission as supported by the observed flow.
2. Add a Tauri command in `src-tauri/src/lib.rs` and an accessible prompt/status in `dist/index.html` and `dist/app.js`. Preserve leading zeroes, enforce the wire-format constraints, clear the field on submit/cancel and reject inputs for a stale attempt. A wrong PIN reopens the prompt. Blocked content gets a reversible status while the session remains alive.
3. Add proposed `tests/session-prompts.test.js` plus fake-control integration tests in `crates/openps-core/tests/core.rs`. Exercise prompt-before-ID, rejection then success, user cancellation, timeout, blocked/resumed content and disconnect while the dialog is open. Check diagnostics for credential leakage.

### [#42 Recover and retry a lost control request safely](https://github.com/Gourav1100/openps-rs/issues/42)

**Current implementation and files.** `crates/openps-rp/src/client.rs` already retries init under a total deadline. The subsequent control GET uses a separate TCP exchange with response leftovers and cipher counters.

1. Define the retry boundary around control-channel establishment. On an eligible missing response, close the old socket, reconnect once and construct the request and cipher state consistently with the negotiated protocol. Confirm with console evidence whether a new nonce/init exchange is required. Never blindly replay PINs or established-session controls.
2. Try the issue's five-second read deadline in a test configuration. Charge both attempts against one total budget. Parse rejection, authentication failure, cancellation and a successful partial response distinctly. Discard all stale receive buffers on a new attempt.
3. Extend `crates/openps-rp/tests/flow.rs` with a scripted peer that withholds the first response, succeeds on retry, or withholds both. Assert exact connection count, deadline, counter synchronization and delivery of bytes after the accepted headers. Hardware-check a lost response followed by immediate reconnect.

### [#43 Use registration probes to diagnose console readiness](https://github.com/Gourav1100/openps-rs/issues/43)

**Current implementation and files.** `crates/openps-discovery/src/lib.rs` exposes `probe_registration`. `RealBackend::register` calls the registration client directly in `crates/openps-core/src/backend.rs`.

1. For local registration, select the probe variant for the console generation and bound the wait. Keep registration over the internet on its existing path. Account for routers or firewalls that suppress UDP even when the registration socket works.
2. Use positive evidence to improve readiness messages. On an inconclusive probe, attempt registration within the same budget. Combine probe and TCP outcomes to distinguish an unreachable console, missing Link Device screen and an explicit rejection. Show the corresponding next action in the pairing UI.
3. Extend `crates/openps-discovery/tests/tester_discovery.rs` and `crates/openps-core/tests/core.rs` for affirmative probe, silence with TCP success, refusal, wrong code and cancel. Validate on the Link Device screen and away from it for each available console generation.

### [#44 Discover consoles across active network interfaces](https://github.com/Gourav1100/openps-rs/issues/44)

**Current implementation and files.** `RealBackend::scan` supplies default discovery targets unless the caller selects explicit addresses. Broadcast destination choice belongs in `crates/openps-discovery/src/lib.rs`.

1. Add proposed `crates/openps-discovery/src/interfaces.rs` to enumerate up IPv4 interfaces with usable broadcast addresses. Keep interface identity with each destination so packets use the intended egress. Handle duplicate subnets, loopback and point-to-point/VPN interfaces explicitly.
2. Build a bounded scan schedule with one overall timeout and deduplicate replies by console identity. Preserve explicit unicast scans and the existing limited-broadcast fallback when enumeration is unavailable. Measure the need for repeated sends before adopting the historical five-send suggestion.
3. Use injected interface lists in `crates/openps-discovery/tests/tester_discovery.rs`. Cover Wi-Fi plus Ethernet, no eligible interfaces, duplicate replies, permission failure and explicit targets. Verify discovery on a multi-interface host and record interface type and time to first response.

### [#45 Implement bounded PS4 protocol-version negotiation](https://github.com/Gourav1100/openps-rs/issues/45)

**Current implementation and files.** `crates/openps-rp/src/session.rs` already has a downgrade rule and a separate busy-console retry. `init_with_retries` in `crates/openps-rp/src/client.rs` owns attempt execution.

1. Parse optional discovery system-version in `crates/openps-discovery/src/lib.rs`. Preserve absence and compare version components numerically. Treat discovery as a hint and keep response reason/version authoritative. For PS4 evaluate 80108b11 and lower-server-version cases against the issue's policy.
2. Limit downgrade to supported versions and two decreasing steps. Keep 80108b10 on the bounded busy path. Preserve the PS5 path. Share a total connection deadline with I/O retries and produce a useful final error when the lowest supported version fails.
3. Extend the existing retry table in `crates/openps-rp/src/session.rs` and fake-peer tests in `crates/openps-rp/tests/flow.rs`. Cover missing/equal/lower/malformed versions, busy, exhaustion and PS5. Record which PS4 firmware confirms each negotiation branch.

### [#46 Handle macOS sleep/wake and connected-session display-sleep assertions](https://github.com/Gourav1100/openps-rs/issues/46)

**Current implementation and files.** The macOS shell owns application lifecycle in `src-tauri/src/lib.rs`. Core owns connect/disconnect and must serialize a sleep notification with user actions and reconnect.

1. Add proposed `src-tauri/src/power.rs` under macOS configuration. Register power notifications once, dispatch will-sleep into the existing cancellation/disconnect path, and release observers on shutdown. Track assertion ownership with a drop guard tied to the active session.
2. Acquire a display-sleep assertion on successful connection. Release it on every terminal path, setup failure and app exit. Make repeated notifications idempotent. Wake returns the shell to a usable state, with fresh handles for the next session.
3. Use a fake power adapter to count acquisition/release during connect, failure, sleep, wake and reconnect. On a Mac, inspect assertion lifetime during an actual sleep cycle and separately measure whether controller-only GameController input resets the idle timer. Document results in the hardware record for #58.

### [#47 Expose validated custom bitrate in stream settings](https://github.com/Gourav1100/openps-rs/issues/47)

**Current implementation and files.** `dist/app.js` offers Auto and four manual presets. `crates/openps-core/src/types.rs` validates saved settings against that list while `crates/openps-takion/src/launch.rs` supports a wider range.

1. Add Custom to the stream settings in `dist/index.html` and `dist/app.js`. Label the display unit Mbit/s and store integer kbit/s. Define decimal precision so 30.5 Mbit/s round-trips as 30500. Keep Auto represented by its existing sentinel and retain existing preset values.
2. Accept 2000 through 100000 inclusive in the core validator and use the same limits at the UI boundary. Reject blanks, non-finite inputs, overflow and values outside the range with a field-specific message. Feed valid values through the normal launch path. Show the requested rate distinctly from measured delivery.
3. Extend `tests/display-settings.test.js` and the existing option/launch unit tests. Cover both endpoints, a fractional Mbit/s value, reload, switching to and from Auto, and invalid input preserving the prior saved setting. Inspect the serialized launch value and qualify fixed-rate sessions under #58.

### [#48 Make Auto bitrate probing cancellable and evaluate sustained-loss adaptation](https://github.com/Gourav1100/openps-rs/issues/48)

**Current implementation and files.** `crates/openps-core/src/netlink.rs` probes link characteristics. `crates/openps-core/src/core.rs` chooses the Auto request and owns attempt cancellation and fallback.

1. Launch the link probe alongside control establishment. Carry the attempt ID and cancellation token into child-process polling, terminate and reap a cancelled probe, and bound the wait at launch. If the result is late, proceed with the existing resolution default and discard stale results.
2. Cache successful probes by interface and route identity with an expiry. Invalidate on route changes and wake. Evaluate a Wi-Fi ceiling and sustained-loss step-down as a separate experiment after #50 and #55. Record how a new target reaches the console and whether it requires reconnecting. Leave manual bitrate untouched.
3. Inject slow, failed, cached, cancelled and stale probes into `crates/openps-core/tests/core.rs`. Compare wired and Wi-Fi clips at equivalent scene motion, recording requested/delivered bitrate, stalls, loss and reconnects. Change policy only after a measured gain and document how to revert it.

### [#49 Handle transient ENETDOWN/EHOSTDOWN send failures](https://github.com/Gourav1100/openps-rs/issues/49)

**Current implementation and files.** `is_transient` in `crates/openps-session/src/link.rs` classifies OS send errors. Device sleep or temporary interface loss can surface as network-down or host-down.

1. Expand only the relevant target-specific classification, preferably using available named platform constants. Darwin raw values 50 and 64 must stay scoped to Darwin. Trace how a transient send returns to `crates/openps-session/src/runner.rs` so the loop continues handling timers and cancellation.
2. Preserve existing idle timeout and bound any retry delay. Drop expired real-time data according to the existing link contract. Ensure a permanently down interface still ends the session cleanly and does not spin.
3. Add target-gated classification cases and scripted outage/recovery in `crates/openps-session/tests/tester_session.rs`. Cover one transient error, sustained errors, unrelated fatal errors and disconnect during outage. Record a real Wi-Fi interruption and recovery on macOS.

### [#50 Show packet-loss percentage and poor-network status in the HUD](https://github.com/Gourav1100/openps-rs/issues/50)

**Current implementation and files.** `ConnectionQualityPayload` already has optional `loss_percent`, `upstream_loss`, RTT and bitrate fields in `crates/openps-takion/src/proto.rs`. `crates/openps-stream/src/stream.rs` surfaces miscellaneous messages via `Event::Message`.

1. Handle connection quality at the stream-to-core event boundary. In `crates/openps-core/src/events.rs` expose an optional timestamped percentage with explicit direction and provenance. Verify units from a trace before converting values. Keep local packet counters and console reports distinct.
2. Coalesce HUD updates in `dist/app.js`. Show unknown on absent or stale samples, reset on reconnect, and use sustained degradation and recovery thresholds for the poor-network hint. Record threshold rationale from representative wired/Wi-Fi sessions.
3. Extend `crates/openps-stream/tests/stream.rs` and add proposed `tests/network-quality.test.js` for zero loss, missing fields, non-finite values, delayed samples and recovery around the threshold. Compare the HUD against recorded source samples before making #48 consume the signal.

### [#51 Increase log retention and redact shareable network identifiers](https://github.com/Gourav1100/openps-rs/issues/51)

**Current implementation and files.** `src-tauri/src/lib.rs` configures the logging plugin and an opt-in tracing rotation policy. Core and discovery messages can carry console addresses. The issue asks for more default history and redaction of shareable diagnostics.

1. Measure current default retention on the packaged build. Choose explicit per-file size, file count and total disk budget that preserve a failed connection plus its lead-up. Exercise the plugin's rotation semantics at the boundary. Keep private permissions on current and rotated files.
2. Create proposed `src-tauri/src/diagnostics.rs` for the shareable output path. Inventory file logs, activity messages, structured values and rotated files included in export. Replace LAN IP/MAC identifiers consistently within one export. Omit credentials, PINs and raw media/key material. Document the retained window in `docs/USAGE.md`.
3. Test rotation with a small test budget and compare exported text against seeded address, MAC and credential cases, including IPv6, mixed-case MACs and addresses with ports. Check output remains readable and diagnostics cannot be exported from another session accidentally.

### [#52 Authenticate inbound control/media and audit key-position derivation](https://github.com/Gourav1100/openps-rs/issues/52)

**Current implementation and files.** The issue calls for verification of inbound control and media. The relevant boundaries are tag layout in `crates/openps-packets/src/lib.rs`, crypto state in `crates/openps-crypto/src/lib.rs` and dispatch in `crates/openps-stream/src/stream.rs`.

1. Inventory packet layouts per supported protocol and document which fields are authenticated, starting with control. Validate derivation against independent known-answer vectors, including epoch changes, reordering and wrapping wire positions. Keep an extended internal position and serialize only the protocol-defined width.
2. Separate candidate position/key calculation from committing receive state. Verify with a constant-time tag check before dispatching control or releasing media. An invalid or unsupported authenticated record must leave receive counters, active keys and session state unchanged. Qualify control first, then audio/video independently.
3. Extend `crates/openps-crypto/tests/tester_crypto.rs`, `crates/openps-packets/tests/tester_packets.rs` and `crates/openps-stream/tests/tester_stream.rs`. Use synthetic keys, positive and negative vectors, duplicate records and valid later traffic. Require PS4/PS5 compatibility evidence before marking each path complete. Publish aggregate rejection counts only.

### [#53 Audit and correct outbound CTR key-position advancement](https://github.com/Gourav1100/openps-rs/issues/53)

**Current implementation and files.** `send_feedback` and `send_congestion` in `crates/openps-stream/src/stream.rs` share packet-construction and authentication concerns with control and history sends. Audit every sender before changing the allocator.

1. Build a table of packet family, reserved byte length, encrypted span, tag overhead, on-wire position and retransmission semantics. Compare against approved protocol/reference vectors. Validate the historical payload-plus-overhead proposal for each family independently.
2. Make one owner allocate checked, non-overlapping absolute stream ranges. Convert to the wire representation only when encoding. Preserve byte-identical retransmissions where required and allocate fresh ranges for fresh payloads. Check interaction with #52 at wrap and reserve a documented path for #57.
3. Add mixed-length/packet-family coverage in `crates/openps-stream/tests/stream.rs` and independent crypto vectors in `crates/openps-crypto/tests/tester_crypto.rs`. Assert disjoint ranges, wrap behavior and correct retry semantics. Verify controller input, congestion reports and reconnect on a real console before rollout.

### [#54 Evaluate ECDH signature verification with diagnostic-first rollout](https://github.com/Gourav1100/openps-rs/issues/54)

**Current implementation and files.** `crates/openps-takion/src/ecdh.rs` and the BANG transition in `crates/openps-takion/src/handshake.rs` own the peer-key exchange. The issue proposes evaluating the console signature first.

1. Confirm the signature encoding, key source and signed data with documented/reference or consented fixture evidence. Introduce a pure verifier returning matched, mismatched or unavailable, including malformed-length handling. Use the existing approved primitives and constant-time comparison.
2. Integrate aggregate diagnostic outcomes at the handshake boundary. Record protocol generation and result without peer keys, signatures or session secrets. Start with observation. Document a separate compatibility and enforcement decision after the supported peer matrix is populated.
3. Extend `crates/openps-takion/tests/handshake.rs` and `crates/openps-takion/tests/tester_takion.rs` with fixed synthetic vectors, missing data, malformed input and diagnostics behavior. Include PS4/PS5 firmware observations and require review of unexplained mismatches before enforcement.

### [#55 Capture and evaluate congestion reporting during stalls](https://github.com/Gourav1100/openps-rs/issues/55)

**Current implementation and files.** The one-second timer and loss estimator live in `crates/openps-stream/src/stream.rs`. The issue comment adds an independent question about the optional 5% clamp after FEC accounting.

1. Instrument sampled intervals with received, missing, recovered and reported counts. Distinguish a valid zero-loss sample from an interval with zero observations. Record media progression, recovery and encoder reaction without saving payloads. Fixed mode keeps its existing reporting contract.
2. Run two comparisons separately. First compare the existing empty report against silence during a stall. Then hold stall behavior fixed and compare existing feedback with the optional 5% cap on active intervals. Use the same loss schedules and game scene. Evaluate recovery time, quality, stalls and session survival.
3. Extend `crates/openps-stream/tests/tester_stream.rs` for empty windows, FEC recovery, sustained loss and return to normal. Preserve current defaults when evidence is inconclusive. Document the two decisions separately and pass the usable sustained-loss signal to #48.

The [follow-up comment](https://github.com/Gourav1100/openps-rs/issues/55#issuecomment-6969998927) adds the clamp comparison to the original stall investigation.

### [#56 Support bounded AIA PEM/redirect recovery without weakening host restrictions](https://github.com/Gourav1100/openps-rs/issues/56)

**Current implementation and files.** `aia_url_allowed`, `http_fetch` and the verifier in `crates/openps-remote/src/tls.rs` implement recovery for a missing intermediate. The current design retries normal verification with a fetched certificate.

1. Extend the bounded response decoder to accept a DER certificate or a bounded PEM certificate representation. Define maximum response size, cert count and total deadline. Reject malformed or oversized content deterministically.
2. Handle redirects explicitly with a small hop limit and loop detection. Resolve a relative Location against the previous URL and reapply the existing scheme, hostname and path policy before every network access. Treat the result only as an intermediate and run normal trust, time and hostname checks.
3. Extend the file's existing local-PKI and injected-fetch tests. Cover valid DER/PEM, allowed relative and absolute redirects, blocked destinations, loops, oversized bodies and an untrusted chain. Confirm the recovery branch is entered only for the existing missing-issuer case.

### [#57 Implement microphone capture and Remote Play voice chat](https://github.com/Gourav1100/openps-rs/issues/57)

**Current implementation and files.** Control-message builders exist, while the full microphone path requires capture, encoding, packetization, session lifecycle and user controls. Existing receive/audio code lives in `crates/openps-audio/src/opus.rs` and `media.rs`.

1. First establish a known-good media contract for one supported console/client combination. Record format, channels, sample rate, frame duration, enable/mute transitions and packet framing using synthetic audio. Resolve allocation with #53. Add proposed `crates/openps-audio/src/mic.rs` for bounded PCM capture and `crates/openps-audio/src/encoder.rs` for Opus. Export via `crates/openps-audio/src/lib.rs` and include platform dependencies only where supported.
2. Update `crates/openps-packets/src/lib.rs`, `crates/openps-stream/src/stream.rs` and `crates/openps-session/src/runner.rs` to send paced frames with the established session's position allocator. Add capability, explicit opt-in, permission status and mute through `src-tauri/src/lib.rs`, `dist/index.html` and `dist/app.js`. In the macOS installer, update `scripts/install.sh` where it writes `Contents/Info.plist`. Supply `NSMicrophoneUsageDescription` in every supported packaging path and inspect the installed bundle before asking for capture permission. Reuse `ControlCommand::MicRequest` and `MicStatus { muted }` in `crates/openps-core/src/control.rs`. Stop capture and flush queued samples on mute, disconnect, device loss, blocked permission or sleep.
3. Add proposed `crates/openps-audio/tests/microphone.rs` with a synthetic tone and fake capture clock. Verify frame sizes, bounded queues, mute silence, denied permission, hot unplug/reopen and teardown. Qualify packaged builds on a console voice call with a consenting listener, including a reconnect and a muted interval. Defer other platforms until a capture backend and permission flow exist.

### [#58 Complete outstanding controller, haptics and video hardware checks](https://github.com/Gourav1100/openps-rs/issues/58)

**Current implementation and files.** This issue is a hardware checklist spanning input, haptics and video. Existing harnesses include `crates/openps-gamepad/tests/hardware.rs`, `crates/openps-gamepad/tests/haptics.rs` and `crates/openps-video/tests/tester_vt.rs`.

1. Create proposed `docs/qa/todo-audit-hardware.md` with one row per case, build SHA, app version, console/pad firmware, OS, transport, reproduction steps, expected/observed result and evidence. Run ten LT+RT press/release cycles on a recorded final build and on 0.2.0 if available, then the current release. Check simultaneous and independent release, two-finger slot IDs when finger one lifts first, and release while unfocused followed by refocus/resnapshot.
2. On USB and Bluetooth check default strength and Strong/Medium/Weak/Off for rumble and haptic output, including 0x0630 and older/unknown pad firmware where available. Check adaptive-trigger strength changes and Off releasing effects. Verify USB haptics-to-rumble feel and timed motor stop, Bluetooth voice-coil smoothness in-game and rumble returning without sticking. Record a genuine MotionReset and orientation warm-up.
3. Exercise the first-picture watchdog and HEVC/HDR-to-H.264 retry, then dead VideoToolbox session recovery. Mark injected decoder failures explicitly. Run fixed-bitrate gameplay for several minutes and verify that congestion reports stay off and the session stays connected. File narrowly scoped fixes against `crates/openps-gamepad/src/`, `crates/openps-core/src/picture.rs` or `crates/openps-video/src/` only for reproduced failures. Keep unavailable equipment and unrun cases visible.

### [#59 Validate haptic/audio classification against Takion v12 flags](https://github.com/Gourav1100/openps-rs/issues/59)

**Current implementation and files.** `AudioPacket` in `crates/openps-packets/src/lib.rs` uses the size threshold above 80. `crates/openps-stream/src/audio.rs` also defines a threshold and `stream.rs` routes packets to consumers.

1. Capture consented PS5 runs with known audio-only and active haptic events. Record version, packet length, candidate v12 flag at the historical byte offset, and both proposed classifications. Verify the offset belongs to the negotiated layout before interpreting it. Publish only aggregate metadata and synthetic fixture equivalents.
2. Introduce one version-aware classifier after evidence establishes flag semantics. Handle short headers and unknown versions explicitly. Keep the qualified legacy behavior for versions lacking the flag. Route each accepted unit to exactly one consumer and retain the haptics-disabled policy.
3. Extend `crates/openps-packets/tests/tester_packets.rs` and `crates/openps-stream/tests/tester_stream.rs` for small/large audio, small/large haptics, sizes around 80, truncated headers and supported versions. Verify clean audio and intended haptic output on hardware. If evidence disagrees with the proposed flag, document that result before changing routing.

## File ownership for changes spanning several issues

| Files to update | Issue owners | Contract to agree before editing |
|---|---|---|
| `crates/openps-rp/src/client.rs`, `crates/openps-core/src/backend.rs`, `crates/openps-core/src/control.rs` | #37, #41, #42, #45 | Keep one owner of the live control socket, buffered bytes and cipher counters throughout init, PIN entry and streaming. Specify which methods can run while waiting for an ID. Update demo and fake implementations of the backend traits in the same change. |
| `crates/openps-session/src/lib.rs`, `crates/openps-session/src/runner.rs`, `crates/openps-core/src/events.rs` | #39, #40, #41, #46, #50 | Map teardown, retries and user-visible notices from the same terminal outcome. A late notice from the old session cannot dismiss a newer session's PIN prompt or release its power assertion. |
| `crates/openps-stream/src/audio.rs`, `crates/openps-stream/src/stream.rs`, `crates/openps-packets/src/lib.rs` | #50, #52, #53, #55, #57, #59 | Define which layer verifies a packet, interprets its type, counts it for feedback and hands it to an output. Test that an audio unit is counted once even when its output is disabled. Keep microphone transmit accounting distinct from received audio. |
| `dist/index.html`, `dist/app.js`, `src-tauri/src/lib.rs`, `docs/USAGE.md` | #40, #41, #43, #47, #50, #51, #57 | Define event names, nullable fields, units, session identity and platform capability in Rust before wiring each control. Cover the ordinary UI action, an asynchronous failure and reconnect. Update user instructions in the PR that makes each feature available. |
| `crates/openps-core/src/core.rs`, `crates/openps-core/src/netlink.rs` | #40, #46, #47, #48 | Maintain one effective launch request for each attempt. Tests should cover shutdown during a probe, explicit bitrate during a route change, and connect immediately after wake. |

### Proposed new files and when to add them

| New file | Contents and condition for creation |
|---|---|
| `crates/openps-discovery/src/interfaces.rs` | #44. Isolate OS interface enumeration from pure destination selection. Register the internal module in the discovery crate root. |
| `src-tauri/src/power.rs` | #46. Own native observer handles and the assertion guard. Gate native dependencies in `src-tauri/Cargo.toml`. Keep acquisition and release testable with a small fake. |
| `src-tauri/src/diagnostics.rs` | #51. Build the redacted sharing path and exercise it with text and structured samples. Register the module from the shell and use it for each shareable export. |
| `tests/session-prompts.test.js`, `tests/network-quality.test.js` | #41 and #50. Exercise the user-facing controls and state transitions. Follow the repository's existing Node test entry point so desktop CI picks them up. |
| `crates/openps-audio/src/mic.rs`, `crates/openps-audio/src/encoder.rs`, `crates/openps-audio/tests/microphone.rs` | #57. Keep device lifetime, Opus packet generation and deterministic test inputs separate. Update the crate manifest only for the native capture and Opus features the implementation uses. |
| `docs/qa/todo-audit-hardware.md` | #58. Create when the hardware work starts. Link the individual runs and conclusions for #34, #35, #46, #47, #48, #55 and #59. Use explicit pending, pass, fail and unavailable states per case. |

## Verification and handoff

| Scope | First executable check | Additional evidence for review |
|---|---|---|
| Registration, discovery, session startup | `cargo test --locked -p openps-rp -p openps-discovery -p openps-core` | Fake peers script the exact order of replies, cancellation and timeout. Assert final persisted state and count connection attempts. |
| Handshake, transport, congestion, cryptography | `cargo test --locked -p openps-session -p openps-stream -p openps-takion -p openps-crypto -p openps-packets` | Independent known-answer vectors for crypto, fake time for retries and sample windows, physical-console evidence for interoperability. |
| Certificate recovery | `cargo test --locked -p openps-remote --features live` | Run local-PKI cases with an injected fetcher and check the number and destinations of fetch calls. |
| UI and persisted options | `node --test tests/*.test.js` and the core settings tests | Drive the actual settings, pairing or in-session control through save, reload and reconnect. Cover keyboard-only prompt cancellation and duplicate events. |
| macOS media, power and controller | `cargo test --locked -p openps-audio -p openps-video -p openps-gamepad` on macOS | Use the packaged build for OS permission prompts and device lifecycle. Record test prerequisites and which native cases actually executed. |

For every implementation PR, record the audited revision and expected behavior, the exact command or device steps, the observed outcome, and the decision. For changes to compatibility defaults, include the prior behavior and the smallest code/configuration change that restores it. Preserve independent passing behavior when reverting an experiment. A device-gated issue can conclude with a documented decision to keep existing behavior if the evidence supports it. An unavailable device or missing trace leaves that check pending.

For capture comparisons, record app SHA, console generation and firmware, OS, wired/Wi-Fi, negotiated codec/profile/bitrate and the timing origin. Add controller transport and firmware for #58–59. Compare one variable per run, use the same scene where practical, and report the range across repetitions. Keep raw captures private. Attach redacted timing/counter summaries or deterministic synthetic fixtures to the implementing PR. Annotate which outcomes came from a fake peer, a decoder failure injection, a real console or manual observation.
