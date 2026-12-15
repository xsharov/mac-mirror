# Input and drag diagnostics

Diagnostics are recorded automatically on each machine. In **Settings → Input diagnostics**, reproduce the issue and press **Save report** on both computers while the problem is visible. **Open logs folder** opens the reports and the rolling logs. Keep both reports: a receiver cannot determine whether missing movement was lost before capture, in the sender queue, or on the network.

The card shows the actual running application version. macOS copies on the Desktop and in Applications can be different versions.

The recorder uses a separate thread, a bounded event channel, atomic counters and bounded history. It writes a one-second sample and low-frequency drag events. Logs rotate at 8 MiB, retaining one previous file. A saved JSON report contains up to 1,200 recent records. Clipboard payloads, key codes, mouse coordinates and file names are not logged.

## Reading a report

### Checking mouse stalls on a Mac

After a pause, select **Settings → Input diagnostics → Check Wi-Fi** on the receiving Mac. Only this button queries the macOS unified log. It looks for AWDL (Apple Wireless Direct Link) activity and Universal Control requests. It does not change the network or access the microphone. Select **Save report** after the check to include its summary under `wifiCheck`. Raw macOS log messages and device identifiers are discarded. The report can still be saved when macOS does not provide these events.

The check uses up to 15 minutes of the current session’s retained records. The displayed times show the actual window. A gap counts once if any part of it intersects an observed AWDL period. An incoming request can occur while Universal Control is off on the receiving Mac. A match is a timing correlation. Other services share AWDL, and macOS can omit markers. Missing markers do not rule out Wi-Fi delays. Try the same movement with Universal Control off on the other Mac or iPad, or with a wired connection.

Each `input.motion_gap` records a single pair of consecutive motion packets with more than 16 ms of excess delivery time. `sourceUs` comes from the sender’s relative timestamps. `readGapUs` measures time between socket reads. `kernelGapUs` subtracts the change in waiting time for **both** packets, when available. `kernelWaitUs` measures how long the later packet waited to be read. `queueUs` measures the subsequent wait before the engine processed it. `dragging` indicates whether a button was held. None of these fields records a position or a key. Delays already present at the kernel can include sender scheduling and delivery across the network.

Only stamped motion pairs with at most 16 ms between source events and at most five seconds between reads count toward `motionIntervals`. Reliable events, scrolls and discontinuities in sequence numbers interrupt the measurement. Per-second maxima elsewhere in the report can come from different motion pairs.

### Timing and queue metrics

| Signal | Meaning |
| --- | --- |
| `captured`, `udpQueued`, `udpSent` | Events leaving the capture backend, entering the UDP sender, and successfully submitted to the socket. Capture also includes reliable keys/buttons, so these rates need not be equal. |
| `udpReceived`, `udpInvalid`, `udpRejected` | Successfully decoded datagrams, malformed datagrams, and datagrams outside the active input session. |
| `emulationQueued`, `emulationApplied`, `emulationErrors` | Events handed to the native input worker, calls completed successfully, and errors. A successful API call alone does not prove the target application received the event. |
| `captureBackendDrops` | The Windows capture dependency reported a full native event channel. This happens before the application's capture queue. |
| `queues` | Current pending capture, UDP-send, network and emulation events. Sustained growth indicates a consumer is not keeping up. |
| `maxUs.captureQueue`, `udpSendQueue`, `networkQueue`, `emulationQueue` | Maximum local waiting time during the sample interval. These use local monotonic clocks; they do not estimate one-way network latency. |
| `maxUs.runtimeLate` | Lateness of an independent 10 ms probe on the input runtime. A large value means the runtime was blocked or not scheduled. |
| `maxUs.udpSendCall` | Time in the socket send operation, including waits for write readiness. |
| `maxUs.udpKernelWait` | On a supported IPv4 Mac socket, time from the kernel receive timestamp to the application reading the datagram, using the local Mach clock. It includes time waiting in the socket queue. |
| `maxUs.motionDeadlineLate` | Time the Mac input worker exceeded the scheduled dispatch deadline for the first motion in a paced batch. Deliberate smoothing and early flushes are excluded. |
| `motionPredicted`, `motionCorrected` | macOS cursor posts during extrapolation and reconciliation, including a return to the confirmed point before a button. These are counts of posts. A single stall can produce several posts. |
| `motionPosts`, `maxUs.motionPostGap` | Cursor posts and the largest measured interval between posts. These include predicted and corrective movement. Compare with `motionDelayed16ms` and `maxUs.motionExcessDelay` to distinguish a smoother cursor from better delivery. |
| `maxUs.keyDeliveryExcess` | Extra time between processing consecutive keyboard events relative to their original spacing on Windows. The maximum excludes source intervals over two seconds, long idle gaps and peers without timestamps. This includes transport and processing delays. Key codes and text are never recorded. |
| `maxUs.emulationCall`, `pointerSample`, `pointerPost`, `displayRefresh` | Time spent applying input and in individual CoreGraphics operations. |
| `maxUs.clipboard`, `fileBridge`, `commands`, `engineNetwork`, `engineCapture` | Input-engine handler duration, including awaited work. Compare with runtime lateness to distinguish a blocked runtime from an engine awaiting another service. |
| `activeUs` | Handlers still active when the recorder sampled them, including handlers that never returned. Overlapping operations of one kind report the continuous busy interval beginning with the first call. |
| `udpSequenceJumps`, `udpOutOfOrder` | Sequence jumps and backward/duplicate UDP sequence numbers. TCP and UDP share a sequence space, so jumps are **not a packet-loss count**. |

Each session records version, platform, process ID and wall-clock start time. Events include the wall clock in `unixMs` and monotonic uptime in `atMs`. Use the wall clock to match an event with an OS crash report after the computer has slept. Compare monotonic times within one process only.

### Checking prediction

On the receiving Mac, compare two similar runs with **Linear mouse movement** on. Change **Predict mouse movement** between runs and select **Save and restart**. Keep the network and screen layout unchanged. Move steadily, stop on a small target, reverse direction, click, then drag. Prediction requires recent timestamped motion in a consistent direction and an empty playback queue. It cannot cross a display boundary. A click, scroll, keyboard event or handoff ends prediction immediately.

Windows sends a zero-displacement, zero-timestamp motion datagram after handoff acknowledgement and once after 9 ms without further input. These signals count as UDP traffic and interrupt the sequence of measured motion intervals. A receiving Mac waits for at least one such signal per handoff before predicting. A missing stop signal can cause temporary overshoot. Prediction never changes the confirmed position, which is computed from received deltas. It cannot reconstruct a lost datagram.

### Checking Bluetooth LE

Enable **Bluetooth LE mouse**, **Bluetooth LE keyboard** or both on the two machines with a single local connection. The `bluetooth.state` event reports the mouse in `state` and the keyboard in `keyboard`. Windows advertises a session-specific service. Mac subscribes and confirms a separate challenge for each enabled feature over the control connection. Each feature starts sending only after its own confirmation.

With Bluetooth mouse enabled, macOS also sends authenticated ready and return signals over GATT when supported. TCP still carries both signals. On Windows, `bluetooth.handoff` means the Bluetooth copy won for the current handoff. Its `returning` flag distinguishes return from readiness. `input.acknowledged.waitMs` measures the time from the Windows handoff request to the first confirmation. Compare the Mac `input.return_edge` and Windows `input.return_received` timestamps only when the system clocks are synchronized.

Compare these per-second counters during the same handoff.

| Counter | Meaning |
| --- | --- |
| `bluetoothSent` | Windows completed a GATT motion notification. Pending samples are replaced by the latest cumulative displacement. |
| `bluetoothReceived` | The Mac validated a motion notification for the current peer, session and handoff. Some of these arrive after UDP. |
| `bluetoothApplied` | Bluetooth supplied a movement or idle marker to the Mac input queue. |
| `bluetoothCovered` | The Mac skipped a UDP motion already covered by Bluetooth. This is not a packet loss count. |
| `bluetoothKeysSent` | Windows completed a GATT keyboard notification. The TCP copy is queued first. |
| `bluetoothKeysFirst` | The Mac accepted an in-order keyboard event over Bluetooth before TCP. |

The mouse stream coalesces motion. Keyboard events use a separate bounded FIFO. When it fills or an event waits over 100 ms, TCP still carries the event. Authentication includes the previous reliable input sequence, so a key cannot overtake another key or a mouse button. The receiver counts each accepted reliable event once, regardless of transport.

Use the local connection only on a trusted network. Bluetooth frames use authenticated encryption with key material derived from the two device IDs and session ID exchanged on the existing unencrypted LAN connection. This does not protect against a party observing or modifying the LAN session. The Bluetooth channel carries no mouse buttons, clipboard contents or audio. Keyboard notifications use a separate encryption key. Diagnostics record counts only.

## Loss of control

`network.disconnected` records a lost session, the failure category and the time since the last control frame. Look for `network.connect_failed` (TCP error and OS code where available), `network.handshake_failed` (TCP opened but approval failed) and `network.connected` (session installed). A refused connection can indicate the other application stopped. Compare its session history and OS crash reports before restarting it.

After a session ends, the first retry waits 350 ms. Further retries normally wait two seconds. Touching the edge shortens a pending wait to a minimum of 350 ms without cancelling an active connection attempt. The first handshake response has three seconds. An explicit approval prompt keeps the original five-minute deadline. Input stays local during reconnection and requires a fresh crossing after the link recovers.

On macOS, `clipboard.exception` means the application caught an Objective-C exception while accessing the pasteboard. The clipboard cache is cleared and polling continues. No exception description or clipboard content is recorded. Keep the release panic strategy at `unwind` so the Objective-C exception can reach the handler. The native regression tests use a private pasteboard.

The `input.priority` events report the Windows process class, relative thread priority and success of the HighQoS request for each input worker. On Mac they show the QoS of the engine and emulation threads. Compare `motionExcessDelay` with `udpKernelWait`, `networkQueue` and `motionDeadlineLate` to locate a stall. Each value is an independent maximum within the interval, so two maxima can describe different packets. The Windows runtime probe can also reflect OS timer granularity.

## Returning control after a display change

On the receiving Mac, `input.receiving` records the return edge and a handle for the current handoff. Leaving Windows through its left edge sets the right edge on the Mac. Moving outward there should produce either `input.return_edge` from the incoming pointer motion or `input.return_capture` from the native capture service. The engine sends a TCP `Leave` for the matching handoff. A return can succeed with zero native capture events.

The Mac refreshes its screen bounds when a handoff starts and during movement. After a rotation or display change, the next movement uses the new bounds once refreshed. When idle, `capture.display_changed` marks recreation of the native capture service to discard obsolete screen dimensions. Look for `capture.ready` afterwards.

If control stays on the Mac, use **Release input** on the Mac. Save reports on both devices and check for the receiving and return events with the same handle.

## Drag checkpoints

Windows records `win.drag_enter` when the edge receives an OLE drag and `win.drag_paths_ready` after reading its file list. The foreground application can differ from the drag source. A `win.source_capture` event with `foreground_match: false` means the bridge found the OLE window through its owning thread.

If capture is not yet visible, `win.drag_waiting_for_capture` starts a wait of up to 250 ms on the same edge. Look for `win.drag_capture_resolved` or `win.cancel_source_unavailable`. Leaving before cancellation discards the pending selection (`win.drag_abandoned`). After `win.cancel_requested`, the bridge waits for the original capture to be released. Only `win.cancel_confirmed` starts the transfer. A subsequent drag supersedes any unconfirmed selection that has already left the edge (`win.drag_superseded`).

Mac traces now record `mac.shelf_opened`, `mac.shelf_ready`, `mac.shelf_drag_started`, `mac.shelf_drag_ended` and `mac.shelf_drag_failed`. Reaching the Windows edge opens a normal receiving window and immediately downloads the offered files into a separate local cache. After `Ready`, a fresh mouse press in that window starts an AppKit drag of real local file URLs. There is no automatic continuation of the Windows drag or file-promise session. Closing the window, cancelling a local drag, disconnecting a peer and pruning transfer history do not delete completed staged files. **Transfers → Open files** reopens a closed window while its transfer remains in history.

## Findings from the regression audit

- The previous transparent source window and synthesized AppKit startup are removed. The receiving window uses the user's new mouse press to start a native drag ([Apple API](https://developer.apple.com/documentation/appkit/nsview/begindraggingsession(with:event:source:))). The Windows release latch is also removed; it could deliver a late release after a new local drag had already begun.
- File preparation, payload serialization and hashing previously shared the current-thread input runtime. They now run on dedicated file-transfer workers. The receiving window dispatches asynchronously to the main thread and rate-limits progress updates to ten per second per transfer.
- Capture EOF previously left an always-ready receiver in the engine's event loop and prevented reinitialization. The engine now clears the dead service and permits the normal retry path.
- The capture backend has a small bounded native channel; subsequent capture, UDP-send and emulation queues were unbounded. Runtime stalls can therefore cause a mix of dropped native events and delayed replay. The new counters distinguish these cases; queue overflow is not assumed to be the cause without a captured report.
- A native OLE cancellation test using a known source thread and artificial motion wakeups did not establish that cancellation from a real cross-thread `DragEnter` works. Windows cancellation now defers requests out of that callback and records its confirmation stages; real shell behavior still needs a reproduced report.

The audit does not establish that every intermittent pointer stall has the same cause. Runtime reports from both endpoints are the remaining evidence needed if the issue persists after these changes.
