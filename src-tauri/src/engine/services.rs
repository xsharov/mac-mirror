enum CaptureRequest {
    Create(
        CaptureHandle,
        input_capture::Position,
        oneshot::Sender<Result<(), String>>,
    ),
    Destroy(CaptureHandle, oneshot::Sender<Result<(), String>>),
    Release(oneshot::Sender<Result<(), String>>),
    Terminate(oneshot::Sender<Result<(), String>>),
}

struct CaptureService {
    request_tx: tokio_mpsc::UnboundedSender<CaptureRequest>,
    event_rx: tokio_mpsc::UnboundedReceiver<
        Queued<Result<(CaptureHandle, CaptureEvent), input_capture::CaptureError>>,
    >,
}

impl CaptureService {
    fn start(mut capture: InputCapture) -> Self {
        let (request_tx, mut request_rx) = tokio_mpsc::unbounded_channel();
        let (event_tx, event_rx) = tokio_mpsc::unbounded_channel();
        tokio::task::spawn_local(async move {
            loop {
                tokio::select! {
                    biased;
                    request = request_rx.recv() => {
                        let Some(request) = request else {
                            let _ = capture.terminate().await;
                            break;
                        };
                        match request {
                            CaptureRequest::Create(handle, position, reply) => {
                                let result = capture
                                    .create(handle, position)
                                    .await
                                    .map_err(|error| error.to_string());
                                let _ = reply.send(result);
                            }
                            CaptureRequest::Destroy(handle, reply) => {
                                let result = capture
                                    .destroy(handle)
                                    .await
                                    .map_err(|error| error.to_string());
                                let _ = reply.send(result);
                            }
                            CaptureRequest::Release(reply) => {
                                let result = capture
                                    .release()
                                    .await
                                    .map_err(|error| error.to_string());
                                let _ = reply.send(result);
                            }
                            CaptureRequest::Terminate(reply) => {
                                let result = capture
                                    .terminate()
                                    .await
                                    .map_err(|error| error.to_string());
                                let _ = reply.send(result);
                                break;
                            }
                        }
                    }
                    event = capture.next() => {
                        let Some(event) = event else { break; };
                        diagnostics::count(Counter::Captured);
                        diagnostics::pending(Gauge::Capture, 1);
                        if event_tx.send(Queued::new(event)).is_err() {
                            diagnostics::pending(Gauge::Capture, -1);
                            break;
                        }
                    }
                }
            }
        });
        Self {
            request_tx,
            event_rx,
        }
    }

    async fn create(
        &self,
        handle: CaptureHandle,
        position: input_capture::Position,
    ) -> Result<(), String> {
        let (reply, result) = oneshot::channel();
        self.request_tx
            .send(CaptureRequest::Create(handle, position, reply))
            .map_err(|_| "input capture stopped".to_owned())?;
        result
            .await
            .map_err(|_| "input capture stopped".to_owned())?
    }

    async fn destroy(&self, handle: CaptureHandle) -> Result<(), String> {
        let (reply, result) = oneshot::channel();
        self.request_tx
            .send(CaptureRequest::Destroy(handle, reply))
            .map_err(|_| "input capture stopped".to_owned())?;
        result
            .await
            .map_err(|_| "input capture stopped".to_owned())?
    }

    async fn release(&self) -> Result<(), String> {
        let (reply, result) = oneshot::channel();
        self.request_tx
            .send(CaptureRequest::Release(reply))
            .map_err(|_| "input capture stopped".to_owned())?;
        result
            .await
            .map_err(|_| "input capture stopped".to_owned())?
    }

    async fn terminate(&self) -> Result<(), String> {
        let (reply, result) = oneshot::channel();
        self.request_tx
            .send(CaptureRequest::Terminate(reply))
            .map_err(|_| "input capture stopped".to_owned())?;
        result
            .await
            .map_err(|_| "input capture stopped".to_owned())?
    }

    async fn next(
        &mut self,
    ) -> Option<Result<(CaptureHandle, CaptureEvent), input_capture::CaptureError>> {
        let queued = self.event_rx.recv().await?;
        diagnostics::pending(Gauge::Capture, -1);
        diagnostics::elapsed(Timing::CaptureQueue, queued.at.elapsed());
        Some(queued.value)
    }
}

enum EmulationRequest {
    #[cfg(any(target_os = "macos", test))]
    MotionTick,
    #[cfg(all(test, target_os = "macos"))]
    Pause(oneshot::Sender<thread::ThreadId>, Receiver<()>),
    Create(EmulationHandle, Edge, oneshot::Sender<Result<(), String>>),
    Consume(input_event::Event, EmulationHandle, std::time::Instant),
    Destroy(EmulationHandle, oneshot::Sender<()>),
}

struct EmulationService {
    request_tx: tokio_mpsc::UnboundedSender<EmulationRequest>,
    terminate_tx: tokio_mpsc::UnboundedSender<oneshot::Sender<()>>,
}

impl EmulationService {
    async fn start(
        backend: Option<input_emulation::Backend>,
        linear_mouse_movement: bool,
        #[cfg(target_os = "macos")] predict_mouse_movement: bool,
        #[cfg(target_os = "macos")] windows_russian_layout: bool,
        #[cfg(target_os = "macos")] event_tx: tokio_mpsc::Sender<NetworkEvent>,
    ) -> Result<Self, String> {
        #[cfg(not(target_os = "macos"))]
        let _ = linear_mouse_movement;
        let (request_tx, request_rx) = tokio_mpsc::unbounded_channel();
        #[cfg(target_os = "macos")]
        let request_rx = motion_queue::MotionQueue::new(request_rx);
        let mut request_rx = request_rx;
        let (terminate_tx, mut terminate_rx) =
            tokio_mpsc::unbounded_channel::<oneshot::Sender<()>>();
        let (ready, started) = oneshot::channel();
        let run = move || async move {
            let mut emulation = match InputEmulation::new(backend).await {
                Ok(emulation) => emulation,
                Err(error) => {
                    let _ = ready.send(Err(error.to_string()));
                    return;
                }
            };
            #[cfg(target_os = "macos")]
            let mut pointer = match macos_pointer::MacPointer::new(
                linear_mouse_movement,
                predict_mouse_movement,
                backend == Some(input_emulation::Backend::MacOs),
            ) {
                Ok(pointer) => pointer,
                Err(error) => {
                    emulation.terminate().await;
                    let _ = ready.send(Err(error));
                    return;
                }
            };
            let _ = ready.send(Ok(()));
            let mut handles = HashSet::new();
            #[cfg(target_os = "macos")]
            let mut special = special_keys::SpecialKeys::default();
            #[cfg(target_os = "macos")]
            let mut russian = russian_keys::RussianKeys::default();
            #[cfg(target_os = "macos")]
            let mut keyboard = (backend == Some(input_emulation::Backend::MacOs))
                .then(mac_keyboard::MacKeyboard::default);

            loop {
                #[cfg(target_os = "macos")]
                let next_request = request_rx.recv_until(pointer.can_pace(), pointer.deadline());
                #[cfg(not(target_os = "macos"))]
                let next_request = request_rx.recv();
                let request = tokio::select! {
                    biased;
                    reply = terminate_rx.recv() => {
                        diagnostics::gauge(Gauge::Emulation, 0);
                        #[cfg(target_os = "macos")]
                        {
                            if let Some(keys) = keyboard.as_mut() {
                                keys.release_all();
                            }
                            pointer.release();
                        }
                        emulation.terminate().await;
                        if let Some(reply) = reply { let _ = reply.send(()); }
                        return;
                    }
                    request = next_request => request,
                };
                let Some(request) = request else {
                    #[cfg(target_os = "macos")]
                    {
                        if let Some(keys) = keyboard.as_mut() {
                            keys.release_all();
                        }
                        pointer.release();
                    }
                    emulation.terminate().await;
                    return;
                };

                match request {
                    #[cfg(any(target_os = "macos", test))]
                    EmulationRequest::MotionTick =>
                    {
                        #[cfg(target_os = "macos")]
                        if let Err(error) = pointer.tick() {
                            diagnostics::count(Counter::EmulationErrors);
                            log::error!("could not post a mouse prediction: {error}");
                        }
                    }
                    #[cfg(all(test, target_os = "macos"))]
                    EmulationRequest::Pause(entered, resume) => {
                        let _ = entered.send(thread::current().id());
                        let _ = resume.recv_timeout(Duration::from_secs(5));
                    }
                    EmulationRequest::Create(handle, edge, reply) => {
                        #[cfg(not(target_os = "macos"))]
                        let _ = edge;
                        if handles.insert(handle) {
                            let _ = emulation.create(handle).await;
                            #[cfg(target_os = "macos")]
                            pointer.enter(edge);
                        }
                        let _ = reply.send(Ok(()));
                    }
                    EmulationRequest::Consume(event, handle, queued_at) => {
                        diagnostics::pending(Gauge::Emulation, -1);
                        diagnostics::elapsed(Timing::EmulationQueue, queued_at.elapsed());
                        #[cfg(target_os = "macos")]
                        if pointer.returning() {
                            continue;
                        }
                        let span = Span::new(Timing::EmulationCall);
                        if handles.insert(handle) {
                            let _ = emulation.create(handle).await;
                        }
                        #[cfg(not(target_os = "macos"))]
                        let key_down = matches!(
                            event,
                            input_event::Event::Keyboard(input_event::KeyboardEvent::Key {
                                state: 1,
                                ..
                            })
                        );
                        #[cfg(target_os = "macos")]
                        let result = match event {
                            input_event::Event::Keyboard(key) => {
                                pointer.finish_prediction();
                                match keyboard.as_mut() {
                                    Some(keys) => (|| {
                                        if !special.consume(event, special_keys::perform)?
                                            && !(windows_russian_layout
                                                && russian.consume(event)?)
                                        {
                                            keys.consume(key)?;
                                        }
                                        Ok::<_, String>(true)
                                    })(),
                                    None => Ok(false),
                                }
                            }
                            input_event::Event::Pointer(_) => pointer.consume(
                                event,
                                request_rx.path(),
                                request_rx.last_arrival().unwrap_or(queued_at),
                            ),
                        };
                        #[cfg(target_os = "macos")]
                        let (handled, mut failed) = match result {
                            Ok(handled) => (handled, false),
                            Err(error) => {
                                diagnostics::count(Counter::EmulationErrors);
                                log::error!("native input emulation failed: {error}");
                                (true, true)
                            }
                        };
                        #[cfg(not(target_os = "macos"))]
                        let (handled, mut failed) = (false, false);
                        #[cfg(target_os = "macos")]
                        if pointer.returning() {
                            if let Some(keys) = keyboard.as_mut() {
                                keys.release_all();
                            }
                            let tx = event_tx.clone();
                            tokio::task::spawn_local(async move {
                                let _ = tx.send(NetworkEvent::ReturnEdge(handle)).await;
                            });
                            continue;
                        }
                        if !handled && let Err(error) = emulation.consume(event, handle).await {
                            failed = true;
                            diagnostics::count(Counter::EmulationErrors);
                            log::error!("input emulation failed: {error}");
                        }
                        if !failed {
                            diagnostics::count(Counter::EmulationApplied);
                        }
                        drop(span);
                        #[cfg(not(target_os = "macos"))]
                        if key_down {
                            tokio::task::yield_now().await;
                        }
                    }
                    EmulationRequest::Destroy(handle, reply) => {
                        handles.remove(&handle);
                        #[cfg(target_os = "macos")]
                        {
                            if let Some(keys) = keyboard.as_mut() {
                                keys.release_all();
                            }
                            special = special_keys::SpecialKeys::default();
                            russian = russian_keys::RussianKeys::default();
                            pointer.release();
                        }
                        emulation.destroy(handle).await;
                        let _ = reply.send(());
                    }
                }
            }
        };
        #[cfg(target_os = "macos")]
        thread::Builder::new()
            .name("mac-mirror-emulation".into())
            .spawn(move || {
                priority::configure_interactive("emulation");
                match tokio::runtime::Builder::new_current_thread()
                    .enable_all()
                    .build()
                {
                    Ok(runtime) => LocalSet::new().block_on(&runtime, run()),
                    Err(error) => log::error!("failed to start emulation runtime: {error}"),
                }
            })
            .map_err(|error| error.to_string())?;
        #[cfg(not(target_os = "macos"))]
        tokio::task::spawn_local(run());
        started
            .await
            .map_err(|_| "input emulation failed to start")??;
        Ok(Self {
            request_tx,
            terminate_tx,
        })
    }

    async fn create(&self, handle: EmulationHandle, edge: Edge) -> Result<(), String> {
        let (reply, result) = oneshot::channel();
        self.request_tx
            .send(EmulationRequest::Create(handle, edge, reply))
            .map_err(|_| "input emulation stopped".to_owned())?;
        result
            .await
            .map_err(|_| "input emulation stopped".to_owned())?
    }

    fn consume(&self, event: input_event::Event, handle: EmulationHandle) -> Result<(), String> {
        diagnostics::count(Counter::EmulationQueued);
        diagnostics::pending(Gauge::Emulation, 1);
        self.request_tx
            .send(EmulationRequest::Consume(
                event,
                handle,
                std::time::Instant::now(),
            ))
            .map_err(|_| {
                diagnostics::pending(Gauge::Emulation, -1);
                "input emulation stopped".to_owned()
            })
    }

    async fn destroy(&self, handle: EmulationHandle) {
        let (reply, result) = oneshot::channel();
        if self
            .request_tx
            .send(EmulationRequest::Destroy(handle, reply))
            .is_ok()
        {
            let _ = result.await;
        }
    }

    async fn terminate(&self) {
        let (reply, result) = oneshot::channel();
        if self.terminate_tx.send(reply).is_ok() {
            let _ = result.await;
        }
    }
}
