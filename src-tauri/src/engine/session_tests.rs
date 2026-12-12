use super::*;
use tempfile::tempdir;

fn test_engine(path: &std::path::Path, peers: Vec<PeerConfig>) -> Engine {
    let settings = AppSettings {
        peers,
        ..AppSettings::default()
    };
    Engine::unstarted(
        ConfigStore::new(path),
        settings,
        mpsc::channel().1,
        mpsc::channel().0,
    )
}

#[tokio::test]
async fn failed_saves_keep_the_running_configuration_intact() {
    let directory = tempdir().unwrap();
    let mut peer = PeerConfig::new("192.0.2.1", Edge::Right);
    let mut engine = test_engine(directory.path(), vec![peer.clone()]);
    let before = engine.settings.clone();
    peer.enabled = false;
    assert!(engine.update_peer(peer.clone()).await.is_err());
    assert!(engine.remove_peer(peer.id).await.is_err());
    assert!(
        engine
            .add_peer(PeerConfig::new("192.0.2.2", Edge::Left))
            .await
            .is_err()
    );
    assert!(
        engine
            .update_settings(
                "changed".into(),
                3000,
                false,
                ClipboardShortcuts::default(),
                false,
                false,
            )
            .await
            .is_err()
    );
    assert_eq!(engine.settings, before);
    assert_eq!(engine.snapshot.settings, before);
}
