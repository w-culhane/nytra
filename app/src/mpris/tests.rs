use std::{collections::HashMap, path::PathBuf};

use futures_util::StreamExt;
use mpris_server::zbus::{Connection, ObjectPath, OwnedVariant, Proxy};
use player::{Output, SavedQueue, Track};
use subsonic::Song;

use super::*;

const BUS_NAME: &str = "org.mpris.MediaPlayer2.nytra";
const ROOT: &str = "org.mpris.MediaPlayer2";
const PLAYER: &str = "org.mpris.MediaPlayer2.Player";
const LENGTH_SECONDS: u32 = 12;

struct WaveFile(PathBuf);

impl WaveFile {
    fn new() -> Self {
        let path = std::env::temp_dir().join(format!("nytra-mpris-{}.wav", std::process::id()));
        let rate = 8_000u32;
        let bytes = LENGTH_SECONDS * rate * 2;
        let mut wave = Vec::new();
        wave.extend(b"RIFF");
        wave.extend((bytes + 36).to_le_bytes());
        wave.extend(b"WAVEfmt ");
        wave.extend(16u32.to_le_bytes());
        wave.extend(1u16.to_le_bytes()); // PCM
        wave.extend(1u16.to_le_bytes()); // mono
        wave.extend(rate.to_le_bytes());
        wave.extend((rate * 2).to_le_bytes());
        wave.extend(2u16.to_le_bytes());
        wave.extend(16u16.to_le_bytes());
        wave.extend(b"data");
        wave.extend(bytes.to_le_bytes());
        wave.resize(wave.len() + bytes as usize, 0);
        std::fs::write(&path, wave).unwrap();
        Self(path)
    }

    fn track(&self) -> Track {
        Track {
            song: Song {
                id: "same-song".into(),
                title: "Test track".into(),
                artist: Some("Test artist".into()),
                duration: Some(LENGTH_SECONDS),
                ..Song::default()
            },
            stream_url: String::new(),
            file: Some(url::Url::from_file_path(&self.0).unwrap().into()),
        }
    }
}

impl Drop for WaveFile {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
}

async fn property<T>(properties: &Proxy<'_>, interface: &str, name: &str) -> T
where
    T: TryFrom<OwnedVariant>,
    T::Error: std::fmt::Debug,
{
    let raw: OwnedVariant = properties.call("Get", &(interface, name)).await.unwrap();
    T::try_from(raw).unwrap()
}

async fn until<T>(mut read: impl AsyncFnMut() -> T, matches: impl Fn(&T) -> bool) -> T {
    tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            let value = read().await;
            if matches(&value) {
                return value;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("expected D-Bus state did not arrive")
}

#[tokio::test]
#[ignore = "uses the MPRIS bus name; run with dbus-run-session"]
async fn controls_player_on_session_bus() {
    tokio::time::timeout(Duration::from_secs(20), exercise_controls())
        .await
        .expect("MPRIS integration test timed out");
}

async fn exercise_controls() {
    let wave = WaveFile::new();
    let (player, mut events) = player::spawn(Output::Null);
    let (mpris, notices) = Mpris::new(
        player.clone(),
        Volume {
            level: 1.0,
            muted: false,
        },
    );
    let service = mpris.clone();
    tokio::spawn(async move { service.run(notices, |_| {}).await.unwrap() });
    let mirror = mpris.clone();
    tokio::spawn(async move {
        while let Some(event) = events.recv().await {
            if let Event::Error { title, detail, .. } = &event {
                panic!("{title}: {detail}");
            }
            mirror.event(&event);
        }
    });

    let bus = Connection::session().await.unwrap();
    let dbus = mpris_server::zbus::fdo::DBusProxy::new(&bus).await.unwrap();
    until(
        async || {
            dbus.name_has_owner(BUS_NAME.try_into().unwrap())
                .await
                .unwrap()
        },
        |owned| *owned,
    )
    .await;
    let controls = Proxy::new(&bus, BUS_NAME, "/org/mpris/MediaPlayer2", PLAYER)
        .await
        .unwrap();
    let properties = Proxy::new(
        &bus,
        BUS_NAME,
        "/org/mpris/MediaPlayer2",
        "org.freedesktop.DBus.Properties",
    )
    .await
    .unwrap();

    assert_eq!(
        property::<String>(&properties, ROOT, "DesktopEntry").await,
        crate::APP_ID
    );
    assert!(!property::<bool>(&properties, PLAYER, "CanPlay").await);
    mpris.set_signed_in(true);
    player.send(Command::Restore(SavedQueue {
        tracks: vec![wave.track(), wave.track()],
        current: Some(0),
        unshuffled: None,
        repeat: Repeat::Off,
        position: Duration::ZERO,
    }));
    until(
        async || property::<bool>(&properties, PLAYER, "CanGoNext").await,
        |v| *v,
    )
    .await;
    let metadata = || property::<HashMap<String, OwnedVariant>>(&properties, PLAYER, "Metadata");
    let track_id = async || {
        let mut metadata = metadata().await;
        let path = ObjectPath::try_from(metadata.remove("mpris:trackid").unwrap()).unwrap();
        TrackId::from(path)
    };
    let status = || property::<String>(&properties, PLAYER, "PlaybackStatus");
    let position = || property::<i64>(&properties, PLAYER, "Position");
    let can_seek = || property::<bool>(&properties, PLAYER, "CanSeek");

    let first = track_id().await;
    let tags = metadata().await;
    assert_eq!(
        <&str>::try_from(&tags["xesam:title"]).unwrap(),
        "Test track"
    );
    assert!(!tags.contains_key("xesam:url"));
    let first_entry = first
        .as_str()
        .strip_prefix(TRACK_PATH)
        .unwrap()
        .parse()
        .unwrap();
    let image = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("assets/nytra.png");
    let art_url = url::Url::from_file_path(image).unwrap();
    mpris.set_art(first_entry, art_url.to_string());
    assert_eq!(
        <&str>::try_from(&metadata().await["mpris:artUrl"]).unwrap(),
        art_url.as_str()
    );
    let mut changes = properties
        .receive_signal("PropertiesChanged")
        .await
        .unwrap();
    controls.call::<_, _, ()>("Next", &()).await.unwrap();
    let second = until(async || track_id().await, |id| *id != first).await;
    assert_eq!(status().await, "Stopped");
    mpris.set_art(first_entry, art_url.into());
    assert!(!metadata().await.contains_key("mpris:artUrl"));
    tokio::time::timeout(Duration::from_secs(5), async {
        while let Some(message) = changes.next().await {
            let (interface, changed, _): (String, HashMap<String, OwnedVariant>, Vec<String>) =
                message.body().deserialize().unwrap();
            if interface == PLAYER && changed.contains_key("Metadata") {
                return;
            }
        }
        panic!("PropertiesChanged stream ended");
    })
    .await
    .expect("metadata change did not arrive");

    controls.call::<_, _, ()>("Play", &()).await.unwrap();
    until(async || can_seek().await, |v| *v).await;
    controls.call::<_, _, ()>("Play", &()).await.unwrap();
    controls.call::<_, _, ()>("Pause", &()).await.unwrap();
    controls.call::<_, _, ()>("Pause", &()).await.unwrap();
    until(async || status().await, |s| s == "Paused").await;
    controls.call::<_, _, ()>("Previous", &()).await.unwrap();
    until(async || track_id().await, |id| *id == first).await;
    assert_eq!(status().await, "Paused");
    until(async || can_seek().await, |v| *v).await;

    let mut seeked = controls.receive_signal("Seeked").await.unwrap();
    controls
        .call::<_, _, ()>("SetPosition", &(&second, 2_000_000i64))
        .await
        .unwrap();
    controls
        .call::<_, _, ()>("SetPosition", &(&first, -1i64))
        .await
        .unwrap();
    controls
        .call::<_, _, ()>("SetPosition", &(&first, 99_000_000i64))
        .await
        .unwrap();
    controls
        .call::<_, _, ()>("SetPosition", &(&first, 4_000_000i64))
        .await
        .unwrap();
    let seek = tokio::time::timeout(Duration::from_secs(5), seeked.next())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(seek.body().deserialize::<i64>().unwrap(), 4_000_000);
    assert_eq!(position().await, 4_000_000);
    controls
        .call::<_, _, ()>("Seek", &(-10_000_000i64,))
        .await
        .unwrap();
    until(async || position().await, |p| *p == 0).await;
    controls
        .call::<_, _, ()>("Seek", &(99_000_000i64,))
        .await
        .unwrap();
    until(async || track_id().await, |id| *id == second).await;
    assert_eq!(status().await, "Paused");

    controls.set_property("Shuffle", true).await.unwrap();
    assert!(property::<bool>(&properties, PLAYER, "Shuffle").await);
    controls
        .set_property("LoopStatus", "Playlist")
        .await
        .unwrap();
    assert_eq!(
        property::<String>(&properties, PLAYER, "LoopStatus").await,
        "Playlist"
    );
    controls.set_property("Volume", 0.5f64).await.unwrap();
    assert_eq!(property::<f64>(&properties, PLAYER, "Volume").await, 0.5);
    player.send(Command::SetMuted(true));
    until(
        async || property::<f64>(&properties, PLAYER, "Volume").await,
        |v| *v == 0.0,
    )
    .await;
    controls.set_property("Volume", 0.75f64).await.unwrap();
    assert_eq!(property::<f64>(&properties, PLAYER, "Volume").await, 0.75);
    controls.call::<_, _, ()>("Stop", &()).await.unwrap();
    until(async || status().await, |s| s == "Stopped").await;

    mpris.set_signed_in(false);
    assert!(metadata().await.is_empty());
    controls.call::<_, _, ()>("Play", &()).await.unwrap();
    assert!(!property::<bool>(&properties, PLAYER, "CanPlay").await);
}
