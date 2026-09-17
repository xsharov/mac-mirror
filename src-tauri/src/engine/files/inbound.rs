impl Engine {
    async fn handle_inbound_transfer(
        &mut self,
        binding: TransferBinding,
        address: SocketAddr,
        reader: ReadHalf<TcpStream>,
        writer: WriteHalf<TcpStream>,
    ) {
        let Some(transfer) = self.file_transfers.get(&binding.transfer_id) else {
            return;
        };
        let Some(connection) = self
            .connection_key_for_peer(transfer.peer_id)
            .and_then(|id| self.connections.get(&id))
        else {
            return;
        };
        if transfer.binding != binding
            || connection.session_id != binding.session_id
            || connection.address.ip() != address.ip()
        {
            return;
        }
        let task = self
            .file_transfers
            .get_mut(&binding.transfer_id)
            .and_then(|transfer| {
                if transfer.finalized
                    || transfer.snapshot.status != FileTransferStatus::Connecting
                    || transfer.cancellation.is_cancelled()
                {
                    return None;
                }
                let ManagedFileTransferRole::Incoming {
                    items,
                    promises,
                    destination,
                    started,
                    attempts,
                    ..
                } = &mut transfer.role
                else {
                    return None;
                };
                if *started || *attempts >= MAX_FILE_TRANSFER_ATTEMPTS {
                    return None;
                }
                let destination = destination.clone()?;
                *started = true;
                *attempts += 1;
                transfer.snapshot.status = FileTransferStatus::Transferring;
                transfer.snapshot.error.clear();
                Some((
                    destination,
                    offered_receive_roots(items, promises),
                    transfer.cancellation.clone(),
                ))
            });
        if let Some((destination, offered, cancellation)) = task
            && let Err(error) = spawn_incoming_file_transfer(
                binding.clone(),
                destination,
                offered,
                reader,
                writer,
                cancellation,
                self.event_tx.clone(),
            )
        {
            self.notify_file_failure(binding.transfer_id, &error);
            self.fail_file_transfer(binding.transfer_id, error);
        }
    }
}
