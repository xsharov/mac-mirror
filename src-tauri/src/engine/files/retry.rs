const MAX_FILE_TRANSFER_ATTEMPTS: u8 = 3;
const FILE_TRANSFER_RETRY_BASE: Duration = Duration::from_millis(200);
const INCOMING_TRANSFER_DEADLINE: Duration = Duration::from_secs(6 * 60 * 60);
const OUTGOING_OFFER_TIMEOUT: Duration = Duration::from_secs(30);

impl TransferTaskError {
    fn network(message: String) -> Self {
        Self {
            message,
            retryable: true,
        }
    }

    fn protocol(error: protocol::ProtocolError) -> Self {
        let retryable = matches!(&error, protocol::ProtocolError::Io(_));
        Self {
            message: error.to_string(),
            retryable,
        }
    }

    fn transfer(error: crate::file_transfer::TransferError) -> Self {
        let retryable = error.is_retryable();
        Self {
            message: error.to_string(),
            retryable,
        }
    }
}

impl Engine {
    async fn handle_transfer_prepared(
        &mut self,
        transfer_id: FileTransferId,
        result: Result<PreparedTransfer, String>,
    ) {
        let active = self
            .file_transfers
            .get(&transfer_id)
            .is_some_and(|transfer| {
                !transfer.finalized
                    && !is_terminal_status(transfer.snapshot.status)
                    && matches!(transfer.role, ManagedFileTransferRole::Outgoing { .. })
            });
        if !active {
            return;
        }
        match result {
            Ok(prepared) => {
                if prepared.binding().transfer_id != transfer_id {
                    self.fail_file_transfer(
                        transfer_id,
                        "prepared transfer ID mismatch".to_owned(),
                    );
                    return;
                }
                let prepared = Arc::new(prepared);
                if let Some(transfer) = self.file_transfers.get_mut(&transfer_id) {
                    transfer.snapshot.total_bytes = prepared.manifest().total_bytes;
                    transfer.snapshot.item_count = prepared.root_paths().len();
                    transfer.snapshot.display_name = display_name(
                        &prepared
                            .root_paths()
                            .iter()
                            .map(|path| path.as_str().to_owned())
                            .collect::<Vec<_>>(),
                    );
                    if let ManagedFileTransferRole::Outgoing {
                        prepared: slot,
                        preparing,
                        ..
                    } = &mut transfer.role
                    {
                        *slot = Some(prepared);
                        *preparing = false;
                    }
                }
                self.start_outgoing_file_transfer(transfer_id).await;
            }
            Err(error) => {
                self.notify_file_failure(transfer_id, &error);
                self.fail_file_transfer(transfer_id, error);
            }
        }
    }

    async fn start_outgoing_file_transfer(&mut self, transfer_id: FileTransferId) {
        let Some(peer_id) = self.file_transfers.get(&transfer_id).and_then(|transfer| {
            (!transfer.finalized && !is_terminal_status(transfer.snapshot.status))
                .then_some(transfer.peer_id)
        }) else {
            return;
        };
        let Some(address) = self
            .connection_key_for_peer(peer_id)
            .and_then(|id| self.connections.get(&id))
            .map(|connection| connection.udp_address)
        else {
            self.fail_file_transfer(
                transfer_id,
                "the destination device disconnected".to_owned(),
            );
            return;
        };
        let task = self
            .file_transfers
            .get_mut(&transfer_id)
            .and_then(|transfer| {
                if transfer.finalized
                    || is_terminal_status(transfer.snapshot.status)
                    || transfer.cancellation.is_cancelled()
                {
                    return None;
                }
                let ManagedFileTransferRole::Outgoing {
                    prepared,
                    accepted,
                    started,
                    attempts,
                    ..
                } = &mut transfer.role
                else {
                    return None;
                };
                if !*accepted || *started || *attempts >= MAX_FILE_TRANSFER_ATTEMPTS {
                    return None;
                }
                let prepared = prepared.as_ref()?.clone();
                *started = true;
                *attempts += 1;
                transfer.snapshot.status = FileTransferStatus::Connecting;
                transfer.snapshot.error.clear();
                Some((prepared, transfer.cancellation.clone()))
            });
        if let Some((prepared, cancellation)) = task
            && let Err(error) =
                spawn_outgoing_file_transfer(prepared, address, cancellation, self.event_tx.clone())
        {
            self.notify_file_failure(transfer_id, &error);
            self.fail_file_transfer(transfer_id, error);
        }
    }

    async fn retry_outgoing_file_transfer(&mut self, transfer_id: FileTransferId, generation: u8) {
        let current = self
            .file_transfers
            .get(&transfer_id)
            .is_some_and(|transfer| {
                !transfer.finalized
                    && transfer.snapshot.status == FileTransferStatus::Connecting
                    && matches!(
                        transfer.role,
                        ManagedFileTransferRole::Outgoing {
                            attempts,
                            started: false,
                            ..
                        } if attempts == generation
                    )
            });
        if current {
            self.start_outgoing_file_transfer(transfer_id).await;
        }
    }

    fn retry_file_transfer(
        &mut self,
        transfer_id: FileTransferId,
        error: &TransferTaskError,
    ) -> bool {
        let retry = self
            .file_transfers
            .get_mut(&transfer_id)
            .and_then(|transfer| {
                let attempts = match &mut transfer.role {
                    ManagedFileTransferRole::Outgoing {
                        started, attempts, ..
                    }
                    | ManagedFileTransferRole::Incoming {
                        started, attempts, ..
                    } => {
                        if !retry_is_allowed(
                            transfer.finalized,
                            transfer.snapshot.status,
                            *attempts,
                            error.retryable,
                        ) || transfer.cancellation.is_cancelled()
                        {
                            return None;
                        }
                        *started = false;
                        *attempts
                    }
                };
                transfer.snapshot.status = FileTransferStatus::Connecting;
                transfer.snapshot.current_path.clear();
                transfer.snapshot.error.clear();
                Some((transfer.snapshot.direction, attempts))
            });
        let Some((direction, generation)) = retry else {
            return false;
        };
        match direction {
            FileTransferDirection::Outgoing => {
                let event_tx = self.event_tx.clone();
                tokio::task::spawn_local(async move {
                    sleep(retry_backoff(generation)).await;
                    let _ = event_tx
                        .send(NetworkEvent::TransferRetry(transfer_id, generation))
                        .await;
                });
            }
            FileTransferDirection::Incoming => {
                self.schedule_transfer_deadline(
                    transfer_id,
                    generation,
                    INCOMING_TRANSFER_DEADLINE,
                );
            }
        }
        true
    }

    fn schedule_transfer_deadline(
        &self,
        transfer_id: FileTransferId,
        generation: u8,
        delay: Duration,
    ) {
        let cancellation = self.file_transfers[&transfer_id].cancellation.clone();
        let event_tx = self.event_tx.clone();
        tokio::task::spawn_local(async move {
            tokio::select! {
                _ = cancellation.cancelled() => return,
                _ = sleep(delay) => {}
            }
            let _ = event_tx
                .send(NetworkEvent::TransferDeadline(transfer_id, generation))
                .await;
        });
    }

    fn handle_transfer_deadline(&mut self, transfer_id: FileTransferId, generation: u8) {
        if let Some(transfer) = self.file_transfers.get(&transfer_id)
            && let ManagedFileTransferRole::Outgoing {
                accepted, started, ..
            } = &transfer.role
        {
            if outgoing_accept_is_allowed(
                transfer.finalized,
                transfer.snapshot.status,
                *accepted,
                *started,
            ) {
                let error =
                    "timed out waiting for the receiver to accept the file offer".to_owned();
                self.notify_file_failure(transfer_id, &error);
                self.fail_file_transfer(transfer_id, error);
            }
            return;
        }
        let expired = self
            .file_transfers
            .get(&transfer_id)
            .is_some_and(|transfer| {
                let ManagedFileTransferRole::Incoming {
                    destination,
                    started,
                    attempts,
                    ..
                } = &transfer.role
                else {
                    return false;
                };
                incoming_deadline_is_current(
                    transfer.finalized,
                    transfer.snapshot.status,
                    destination.is_some(),
                    *started,
                    *attempts,
                    generation,
                )
            });
        if expired {
            let error = "timed out waiting for the sender to start the file transfer".to_owned();
            self.notify_file_failure(transfer_id, &error);
            self.fail_file_transfer(transfer_id, error);
        }
    }
}

fn outgoing_accept_is_allowed(
    finalized: bool,
    status: FileTransferStatus,
    accepted: bool,
    started: bool,
) -> bool {
    !finalized && !is_terminal_status(status) && !accepted && !started
}

fn retry_is_allowed(
    finalized: bool,
    status: FileTransferStatus,
    attempts: u8,
    retryable: bool,
) -> bool {
    retryable
        && !finalized
        && !is_terminal_status(status)
        && attempts > 0
        && attempts < MAX_FILE_TRANSFER_ATTEMPTS
}

fn incoming_deadline_is_current(
    finalized: bool,
    status: FileTransferStatus,
    destination_ready: bool,
    started: bool,
    attempts: u8,
    generation: u8,
) -> bool {
    !finalized
        && status == FileTransferStatus::Connecting
        && destination_ready
        && !started
        && attempts == generation
}

fn retry_backoff(attempts: u8) -> Duration {
    FILE_TRANSFER_RETRY_BASE.saturating_mul(attempts.into())
}

#[cfg(test)]
mod file_transfer_retry_tests {
    use super::*;

    #[test]
    fn retry_policy_is_network_only_and_bounded() {
        assert!(retry_is_allowed(
            false,
            FileTransferStatus::Transferring,
            1,
            true
        ));
        assert!(!retry_is_allowed(
            false,
            FileTransferStatus::Transferring,
            1,
            false
        ));
        assert!(!retry_is_allowed(
            false,
            FileTransferStatus::Transferring,
            MAX_FILE_TRANSFER_ATTEMPTS,
            true
        ));
        assert!(
            TransferTaskError::transfer(crate::file_transfer::TransferError::NetworkTimeout(
                "test"
            ))
            .retryable
        );
        assert!(
            !TransferTaskError::transfer(crate::file_transfer::TransferError::Protocol(
                "test".to_owned()
            ))
            .retryable
        );
        assert!(
            !TransferTaskError::transfer(crate::file_transfer::TransferError::Cancelled).retryable
        );
    }

    #[test]
    fn terminal_events_cannot_be_accepted() {
        for status in [
            FileTransferStatus::Completed,
            FileTransferStatus::Failed,
            FileTransferStatus::Cancelled,
        ] {
            assert!(!outgoing_accept_is_allowed(false, status, false, false));
        }
        assert!(outgoing_accept_is_allowed(
            false,
            FileTransferStatus::Preparing,
            false,
            false
        ));
    }

    #[test]
    fn stale_incoming_deadline_is_ignored() {
        assert!(incoming_deadline_is_current(
            false,
            FileTransferStatus::Connecting,
            true,
            false,
            2,
            2
        ));
        assert!(!incoming_deadline_is_current(
            false,
            FileTransferStatus::Connecting,
            true,
            false,
            2,
            1
        ));
        assert!(!incoming_deadline_is_current(
            true,
            FileTransferStatus::Connecting,
            true,
            false,
            2,
            2
        ));
    }
}
