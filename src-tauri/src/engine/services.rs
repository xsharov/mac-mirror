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
        Result<(CaptureHandle, CaptureEvent), input_capture::CaptureError>,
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
                        if event_tx.send(event).is_err() { break; }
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
        self.event_rx.recv().await
    }
}

enum EmulationRequest {
    Create(EmulationHandle, oneshot::Sender<Result<(), String>>),
    Consume(input_event::Event, EmulationHandle),
    Destroy(EmulationHandle, oneshot::Sender<()>),
}

struct EmulationService {
    request_tx: tokio_mpsc::UnboundedSender<EmulationRequest>,
    terminate_tx: tokio_mpsc::UnboundedSender<oneshot::Sender<()>>,
}

impl EmulationService {
    fn start(mut emulation: InputEmulation, linear_mouse_movement: bool) -> Result<Self, String> {
        #[cfg(target_os = "macos")]
        let mut pointer = macos_pointer::MacPointer::new(linear_mouse_movement)?;
        #[cfg(not(target_os = "macos"))]
        let _ = linear_mouse_movement;
        let (request_tx, mut request_rx) = tokio_mpsc::unbounded_channel();
        let (terminate_tx, mut terminate_rx) =
            tokio_mpsc::unbounded_channel::<oneshot::Sender<()>>();
        tokio::task::spawn_local(async move {
            let mut handles = HashSet::new();

            loop {
                let request = tokio::select! {
                    biased;
                    reply = terminate_rx.recv() => {
                        #[cfg(target_os = "macos")]
                        pointer.release();
                        emulation.terminate().await;
                        if let Some(reply) = reply { let _ = reply.send(()); }
                        return;
                    }
                    request = request_rx.recv() => request,
                };
                let Some(request) = request else {
                    #[cfg(target_os = "macos")]
                    pointer.release();
                    emulation.terminate().await;
                    return;
                };

                match request {
                    EmulationRequest::Create(handle, reply) => {
                        if handles.insert(handle) {
                            let _ = emulation.create(handle).await;
                            #[cfg(target_os = "macos")]
                            pointer.reset();
                        }
                        let _ = reply.send(Ok(()));
                    }
                    EmulationRequest::Consume(event, handle) => {
                        if handles.insert(handle) {
                            let _ = emulation.create(handle).await;
                        }
                        let key_down = matches!(
                            event,
                            input_event::Event::Keyboard(input_event::KeyboardEvent::Key {
                                state: 1,
                                ..
                            })
                        );
                        #[cfg(target_os = "macos")]
                        let handled = match pointer.consume(event) {
                            Ok(handled) => handled,
                            Err(error) => {
                                log::error!("mouse emulation failed: {error}");
                                true
                            }
                        };
                        #[cfg(not(target_os = "macos"))]
                        let handled = false;
                        if !handled && let Err(error) = emulation.consume(event, handle).await {
                            log::error!("input emulation failed: {error}");
                        }
                        if key_down {
                            tokio::task::yield_now().await;
                        }
                    }
                    EmulationRequest::Destroy(handle, reply) => {
                        handles.remove(&handle);
                        #[cfg(target_os = "macos")]
                        pointer.release();
                        emulation.destroy(handle).await;
                        let _ = reply.send(());
                    }
                }
            }
        });
        Ok(Self {
            request_tx,
            terminate_tx,
        })
    }

    async fn create(&self, handle: EmulationHandle) -> Result<(), String> {
        let (reply, result) = oneshot::channel();
        self.request_tx
            .send(EmulationRequest::Create(handle, reply))
            .map_err(|_| "input emulation stopped".to_owned())?;
        result
            .await
            .map_err(|_| "input emulation stopped".to_owned())?
    }

    fn consume(&self, event: input_event::Event, handle: EmulationHandle) -> Result<(), String> {
        self.request_tx
            .send(EmulationRequest::Consume(event, handle))
            .map_err(|_| "input emulation stopped".to_owned())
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
