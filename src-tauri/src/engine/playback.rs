use super::{Connection, Engine};
#[cfg(any(target_os = "macos", test))]
use super::{DeviceId, SessionId};
#[cfg(any(windows, test))]
use super::{WireMessage, protocol::PlaybackKey};

impl Engine {
    fn playback_allowed(&self, connection: &Connection) -> bool {
        let peer = self
            .settings
            .peer(self.peer_id_for_connection(connection.key_id));
        match peer {
            Some(peer) => {
                peer.enabled
                    && (connection.outbound
                        || self.settings.is_approved(connection.remote_device_id))
            }
            None => !connection.outbound && self.settings.is_approved(connection.remote_device_id),
        }
    }

    #[cfg(any(windows, test))]
    fn playback_target(&self) -> Option<&Connection> {
        if !self.settings.mirror_media_keys || self.control.is_some() || self.receiving.is_some() {
            return None;
        }
        let mut eligible = self.connections.values().filter(|connection| {
            connection.accepts_media_keys && self.playback_allowed(connection)
        });
        let target = eligible.next()?;
        eligible.next().is_none().then_some(target)
    }

    #[cfg(any(windows, test))]
    pub(super) fn mirror_playback_key(&self, command: PlaybackKey) {
        if let Some(target) = self.playback_target() {
            let _ = target.control_tx.try_send(WireMessage::MediaKey {
                session_id: target.session_id,
                command,
            });
        }
    }

    #[cfg(any(target_os = "macos", test))]
    pub(super) fn accepts_playback_from(&self, id: DeviceId, session_id: SessionId) -> bool {
        self.receiving.is_none()
            && self.control.is_none()
            && self.connections.get(&id).is_some_and(|connection| {
                connection.session_id == session_id && self.playback_allowed(connection)
            })
    }

    #[cfg(target_os = "macos")]
    pub(super) fn queue_playback(
        &mut self,
        command: super::protocol::PlaybackKey,
    ) -> Result<(), String> {
        let sender = if let Some(sender) = &self.playback_tx {
            sender
        } else {
            let (tx, rx) = std::sync::mpsc::sync_channel(16);
            std::thread::Builder::new()
                .name("mac-mirror-playback".into())
                .spawn(move || {
                    for command in rx {
                        if let Err(error) = crate::audio::execute_playback(command) {
                            log::warn!("media command failed: {error}");
                        }
                    }
                })
                .map_err(|error| error.to_string())?;
            self.playback_tx.insert(tx)
        };
        sender.try_send(command).map_err(|error| error.to_string())
    }
}
