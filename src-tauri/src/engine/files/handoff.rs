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
}
