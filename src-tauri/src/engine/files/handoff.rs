impl Engine {
    fn refresh_file_drag_edges(&mut self) {
        let edges = self
            .settings
            .peers
            .iter()
            .filter(|peer| peer.enabled && self.connection_key_for_peer(peer.id).is_some())
            .map(|peer| peer.edge)
            .collect::<Vec<_>>();
        if let Some(bridge) = self.file_bridge.as_ref()
            && let Err(error) = bridge.configure_edges(edges)
        {
            self.set_error(error);
        }
    }

    fn handle_drag_button_released(&mut self, transfer_id: &str) {
        let Some(transfer_id) = self.file_transfer_id(transfer_id) else {
            return;
        };
        let peer_id = self.file_transfers.get(&transfer_id).and_then(|transfer| {
            (transfer.snapshot.direction == FileTransferDirection::Outgoing
                && transfer.snapshot.trigger == FileTransferTrigger::DragDrop
                && !is_terminal_status(transfer.snapshot.status))
            .then_some(transfer.peer_id)
        });
        let Some(peer_id) = peer_id else {
            return;
        };
        let event = protocol::InputEvent::Pointer(protocol::PointerEvent::Button {
            time: 0,
            button: input_event::BTN_LEFT,
            state: 0,
        });
        let control = self.control.as_ref().and_then(|control| {
            (control.active_peer == peer_id)
                .then_some((control.transfer_id, control.acknowledged))
        });
        let Some((control_id, acknowledged)) = control else {
            return;
        };
        if acknowledged {
            self.send_input(peer_id, control_id, event);
        } else if let Some(control) = self.control.as_mut()
            && control.pending_inputs.len() < 256
        {
            control.pending_inputs.push(event);
        }
    }
}
