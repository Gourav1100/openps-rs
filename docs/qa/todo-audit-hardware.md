# TODO Audit verification record

This record accompanies the implementation batch for [the 26-issue audit](https://github.com/Gourav1100/openps-rs/pull/61). Mark each physical run with the checkout SHA, app version, OS, console and controller firmware, USB/Bluetooth or wired/Wi-Fi, codec, and bitrate. Record the expected and observed behavior. Use **pending**, **pass**, **fail**, or **unavailable**. An injected decoder failure and a physical failure are distinct observations.

| Issue | Status | Remaining evidence or scope |
| --- | --- | --- |
| #34 | Pending | Cause a profile change using controlled bandwidth. Record the advertised resolutions and adaptive index, first frame with in-band parameter sets, and time to the first good picture. The capture report identifies transitions. Use `OPENPS_EXPERIMENTAL_ADAPTIVE_PROFILE=1` to try the advertised list order. The fixture covers missing indices, deltas and a successful switch after a keyframe. |
| #35 | Pending | Compare recovery with the current interval and `OPENPS_EXPERIMENTAL_FAST_IDR=1` (200 ms). Record elapsed time from loss through the first good frame, the number of IDR requests and any new stalls. Keep 500 ms until a controlled comparison supports changing it. |
| #36–#41 | Pending hardware | Verify pairing with a colon in the nickname, waiting for the real ID, reordered handshake/reconnect, console shutdown and the login prompt. Confirm the actual passcode result and blocked-content resume on a console. |
| #42–#45 | Pending hardware | Verify a fresh control retry after a missed reply, Link Device readiness, Ethernet/Wi-Fi discovery and negotiation with an older PS4. Use explicit-address discovery as a control. |
| #46–#49 | Pending hardware | Verify real Mac sleep/wake, controller-only idle behavior, custom bitrate and cancelled Auto probing, interface changes and temporary Wi-Fi outages. Compare the baseline with `OPENPS_EXPERIMENTAL_WIFI_CAP=1` (30 Mbit/s). Sustained-loss step-down still requires evidence from #50 and #55. |
| #50–#51 | Pending hardware | Compare reported loss and its units with a controlled run. Confirm copied diagnostics redact console identifiers and retain enough context for a reproduction. |
| #52 | Pending | Validate diagnostic GMAC candidates per control, video and audio format, including reordering and position epochs. Use `OPENPS_EXPERIMENTAL_VERIFY_INBOUND=1` for post-handshake enforcement. The authenticated wrap and tag rejection test uses synthetic records. Check firmware compatibility before using it as the default. |
| #53 | Pending | On the same console/game, compare stock with `OPENPS_EXPERIMENTAL_CTR_SPANS=1`. Verify controller input, connectivity, congestion and reconnect. Test the extended position under a long scripted run. |
| #54 | Pending | Record whether the inbound ECDH signature candidate matches on each tested protocol. Review unexpected mismatches before enforcement. |
| #55 | Pending | Compare the baseline with `OPENPS_EXPERIMENTAL_SKIP_EMPTY_CONGESTION=1` during stalls. Separately compare the baseline with `OPENPS_EXPERIMENTAL_CAP_CONGESTION=1` on active FEC-accounted intervals. Change one variable per run. |
| #56 | Covered by local fixtures | Recheck packaged live TLS when an allowed certificate endpoint serves PEM or redirects. |
| #57 | Pending hardware | Use a packaged macOS app and opt in with **Mic off** in the stream toolbar. On a supported PS4/PS5 voice call, test first-time permission, denial, retry after granting permission, active chat, mute, resume, device loss, upstream audio prohibition, sleep and reconnect. With a consenting listener, confirm intelligibility and that pre-mute audio never replays. Automated tests cover fixed-size Opus, authenticated uplink, bounded queues, mute and a stale permission response. The [reference packet path](https://github.com/chiaki-ng/chiaki-ng/blob/main/lib/src/audiosender.c) informed the framing. |
| #59 | Pending | On Takion 12 compare audio-only and isolated haptic intervals. Compare the size heuristic with `OPENPS_EXPERIMENTAL_V12_HAPTIC_FLAG=1` and confirm neither type reaches the wrong consumer. The flag is considered only when the packet has a 20-byte header. |

## Automated coverage

| Cases | Local evidence |
| --- | --- |
| Registration, connection, passcodes and teardown | Registration parser and fake TCP console tests exercise malformed keys, colon-containing names, a silent control connection, fresh init on retry, session ID timeout and PIN entry. Handshake and session tests exercise early STREAM_INFO, repeated ACKs, cancellation, peer shutdown and disconnect. |
| Discovery, transient network errors and bitrate | The discovery suite covers synthetic replies and explicit targets. Core tests cover validation, persisted settings and reporting Auto connection failures without a lower-bitrate retry. Network-loss tests cover invalid samples, repeated high loss, recovery and expiry. Transport tests cover Darwin transient errors and empty or capped congestion reports. |
| Video and authenticated transport | The pipeline tests exercise profile changes and decoder recovery from fixtures. Stream tests exercise authenticated control/media across the 32-bit wire position boundary, invalid tags, v12 flag decisions and legacy audio headers. These tests use generated frames or synthetic peers. |
| Microphone | Native encoder tests use synthetic PCM. Session tests exercise authenticated uplink, mute, resuming without old audio, and a remote upstream-audio prohibition. Frontend tests exercise opt-in, denial and a permission reply that arrives after disconnect. |
| Local network identifiers and AIA | Frontend tests exercise redaction of copied diagnostics. TLS tests exercise local certificates, PEM and DER, allowed redirects, blocked destinations, loops and bounded responses. |

## Controller, haptics and video checklist (#58)

| Status | Case | Record |
| --- | --- | --- |
| Pending | LT+RT | Ten press/release cycles including simultaneous triggers and staggered release. Run the current build and 0.2.0 if available. |
| Pending | DualSense strength | USB and Bluetooth, default and Strong/Medium/Weak/Off. Cover rumble, haptics and firmware 0x0630 plus older/unknown firmware where available. |
| Pending | Adaptive triggers | Change strength during an effect. Verify Off releases both triggers. |
| Pending | Touch | Place two fingers, lift the first and keep moving the second. Verify stable slot/ID for the remaining finger. |
| Pending | Focus | Release controls while unfocused and refocus. Confirm resnapshot leaves no stuck input. |
| Pending | USB haptics | Verify haptics-to-rumble feel in a game and measure motor stop after output ends. |
| Pending | Bluetooth haptics | Feel voice-coil haptics in-game, check smoothness and confirm ordinary rumble recovers without sticking. |
| Pending | Motion reset | Observe a console MotionReset and check orientation warm-up after it. |
| Pending | First picture | Exercise the watchdog, confirm its message, and inject or observe a decoder failure that leads to an H.264 retry after HEVC/HDR. |
| Pending | VideoToolbox | Reproduce a dead decoder session and verify rebuild and resume on a decodable picture. |
| Pending | Fixed bitrate | Play for several minutes and verify stable connection, measured/requested bitrate and no congestion reports. |

Set `OPENPS_TRANSPORT_AUDIT=1` for opt-in packet metadata and counters. The auth counters summarize control, video and audio in that order. The v12 table groups packets by the legacy size decision and whether the candidate byte equals 2. Capture a baseline with the experiment flag off. A passing synthetic comparison is evidence for local code behavior. Keep private captures on the test machine and share redacted summaries.
