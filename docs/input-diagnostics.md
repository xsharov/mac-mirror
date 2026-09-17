# Input and drag diagnostics

Diagnostics are recorded automatically on each machine. In **Settings → Input diagnostics**, reproduce the issue and press **Save report** on both computers while the problem is visible. **Open logs folder** opens the reports and the rolling logs. Keep both reports: a receiver cannot determine whether missing movement was lost before capture, in the sender queue, or on the network.

The card shows the actual running application version. macOS copies on the Desktop and in Applications can be different versions.

The recorder uses a separate thread, a bounded event channel, atomic counters and bounded history. It writes a one-second sample and low-frequency drag events. Logs rotate at 8 MiB, retaining one previous file. A saved JSON report contains up to 1,200 recent records. Clipboard payloads, key codes, mouse coordinates and file names are not logged.

## Reading a report

| Signal | Meaning |
| --- | --- |
| `captured`, `udpQueued`, `udpSent` | Events leaving the capture backend, entering the UDP sender, and successfully submitted to the socket. Capture also includes reliable keys/buttons, so these rates need not be equal. |
| `udpReceived`, `udpInvalid`, `udpRejected` | Successfully decoded datagrams, malformed datagrams, and datagrams outside the active input session. |
| `emulationQueued`, `emulationApplied`, `emulationErrors` | Events handed to the native input worker, calls completed successfully, and errors. A successful API call alone does not prove the target application received the event. |
| `captureBackendDrops` | The Windows capture dependency reported a full native event channel. This happens before the application's capture queue. |
| `queues` | Current pending capture, UDP-send, network and emulation events. Sustained growth indicates a consumer is not keeping up. |
| `maxUs.captureQueue`, `udpSendQueue`, `networkQueue`, `emulationQueue` | Maximum local waiting time during the sample interval. These use local monotonic clocks; they do not estimate one-way network latency. |
| `maxUs.runtimeLate` | Lateness of an independent 10 ms probe on the input runtime. A large value means the runtime was blocked or not scheduled. |
| `maxUs.emulationCall`, `pointerSample`, `pointerPost`, `displayRefresh` | Time spent applying input and in individual CoreGraphics operations. |
| `maxUs.clipboard`, `fileBridge`, `commands`, `engineNetwork`, `engineCapture` | Input-engine handler duration, including awaited work. Compare with runtime lateness to distinguish a blocked runtime from an engine awaiting another service. |
| `activeUs` | Handlers still active when the recorder sampled them, including handlers that never returned. Overlapping operations of one kind report the continuous busy interval beginning with the first call. |
| `udpSequenceJumps`, `udpOutOfOrder` | Sequence jumps and backward/duplicate UDP sequence numbers. TCP and UDP share a sequence space, so jumps are **not a packet-loss count**. |

Each session records version, platform, process ID and wall-clock start time. Event timestamps within a process use its monotonic uptime. Do not subtract timestamps from different machines as though their clocks were synchronized.

## Drag checkpoints

Windows traces distinguish reaching the OLE drop target, identifying the source capture window, requesting cancellation, and confirming its release. No `win.drag_enter` means the edge target never received the file drag; it is not evidence of failed Escape delivery. A cancellation request by itself is not proof that the source drag ended.

Mac traces distinguish scheduling, dispatch on the main thread, creating the source window, queuing the source-down event, receiving `mouseDown`, AppKit session creation, `willBegin`, movement, end and file-promise callbacks. A startup timeout includes the last observed stage. In particular, `mac.drag_source_down` without `mac.drag_mouse_down` points to event delivery rather than file transfer.

## Findings from the regression audit

- A fully transparent Mac source window is excluded from normal mouse-down hit-testing. Its `ignoresMouseEvents` value does not make transparent pixels a target ([Apple documentation](https://developer.apple.com/documentation/appkit/nswindow/windownumber(at:belowwindowwithwindownumber:))). Startup now addresses an `NSEvent` to the source window through the application's event queue, retaining the real remote press number. AppKit `willBegin` confirms startup.
- File preparation, payload serialization and hashing previously shared the current-thread input runtime. They now run on dedicated file-transfer workers. This removes a demonstrated scheduling dependency, but cannot explain a drag stuck at `WaitingForDrop` before any payload is sent.
- Capture EOF previously left an always-ready receiver in the engine's event loop and prevented reinitialization. The engine now clears the dead service and permits the normal retry path.
- The capture backend has a small bounded native channel; subsequent capture, UDP-send and emulation queues were unbounded. Runtime stalls can therefore cause a mix of dropped native events and delayed replay. The new counters distinguish these cases; queue overflow is not assumed to be the cause without a captured report.
- A native OLE cancellation test using a known source thread and artificial motion wakeups did not establish that cancellation from a real cross-thread `DragEnter` works. Windows cancellation now defers requests out of that callback and records its confirmation stages; real shell behavior still needs a reproduced report.

The audit does not establish that every intermittent pointer stall has the same cause. Runtime reports from both endpoints are the remaining evidence needed if the issue persists after these changes.
