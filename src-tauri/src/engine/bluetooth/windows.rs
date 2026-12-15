use std::{thread, time::Duration};

use ::windows::{
    Devices::Bluetooth::{
        BluetoothError,
        GenericAttributeProfile::{
            GattCharacteristicProperties, GattCommunicationStatus, GattLocalCharacteristic,
            GattLocalCharacteristicParameters, GattServiceProvider,
            GattServiceProviderAdvertisementStatus, GattServiceProviderAdvertisingParameters,
            GattWriteRequest, GattWriteRequestedEventArgs,
        },
    },
    Foundation::{Deferral, TypedEventHandler},
    Storage::Streams::{DataReader, DataWriter},
    Win32::System::WinRT::{RO_INIT_MULTITHREADED, RoInitialize, RoUninitialize},
    core::{GUID, Result},
};
use tokio::{
    sync::{mpsc, watch},
    time::{Instant, sleep, timeout},
};

use super::{
    Channel, Feature, Status, Total,
    packet::{CHARACTERISTIC, SIZE},
};
use crate::diagnostics::{self, Counter};
use crate::engine::NetworkEvent;
use crate::protocol::KeyboardEvent;

#[derive(Clone)]
pub(super) struct ReplyPath {
    pub sender: mpsc::Sender<NetworkEvent>,
    pub id: super::DeviceId,
    pub session_id: super::SessionId,
}

impl ReplyPath {
    fn receive(&self, request: GattWriteRequest) -> Result<()> {
        let value = request.Value()?;
        let mut bytes: super::Feedback = [0; 36];
        if request.Offset()? == 0 && value.Length()? as usize == bytes.len() {
            DataReader::FromBuffer(&value)?.ReadBytes(&mut bytes)?;
            let _ = self.sender.try_send(NetworkEvent::BluetoothFeedback(
                self.id,
                self.session_id,
                bytes,
            ));
        }
        Ok(())
    }
}

struct PendingWrite(Deferral);

impl Drop for PendingWrite {
    fn drop(&mut self) {
        let _ = self.0.Complete();
    }
}

struct Writes(GattLocalCharacteristic, i64);

impl Writes {
    fn listen(port: &GattLocalCharacteristic, path: ReplyPath, status: Status) -> Result<Self> {
        let token = port.WriteRequested(&TypedEventHandler::<
            GattLocalCharacteristic,
            GattWriteRequestedEventArgs,
        >::new(move |_, args| {
            let args = args.ok()?;
            let pending = PendingWrite(args.GetDeferral()?);
            let path = path.clone();
            let status = status.clone();
            args.GetRequestAsync()?.when(move |result| {
                if status.ready(Feature::Mouse)
                    && let Ok(request) = result
                {
                    let _ = path.receive(request);
                }
                drop(pending);
            })
        }))?;
        Ok(Self(port.clone(), token))
    }
}

impl Drop for Writes {
    fn drop(&mut self) {
        let _ = self.0.RemoveWriteRequested(self.1);
    }
}

#[derive(Clone, Copy)]
struct Update {
    transfer: u64,
    sequence: u64,
    time: u32,
    total: Total,
}

struct KeyUpdate {
    transfer: u64,
    sequence: u64,
    previous: Option<u64>,
    event: KeyboardEvent,
    queued: Instant,
}

struct Streams {
    motion: watch::Receiver<Option<Update>>,
    keys: mpsc::Receiver<KeyUpdate>,
    replies: mpsc::Receiver<u64>,
    enabled: Vec<Feature>,
}

impl Streams {
    fn reset(&mut self) {
        self.motion.borrow_and_update();
        while self.keys.try_recv().is_ok() {}
        while self.replies.try_recv().is_ok() {}
    }
}

pub(super) struct Radio {
    latest: watch::Sender<Option<Update>>,
    keys: mpsc::Sender<KeyUpdate>,
    confirmed: mpsc::Sender<u64>,
}

impl Radio {
    pub fn start(
        channel: Channel,
        status: Status,
        mouse: bool,
        keyboard: bool,
        path: ReplyPath,
    ) -> Self {
        let (latest, motion) = watch::channel(None);
        let (keys, key_rx) = mpsc::channel(32);
        let (confirmed, replies) = mpsc::channel(8);
        if cfg!(test) {
            return Self {
                latest,
                keys,
                confirmed,
            };
        }
        let enabled = [
            mouse.then_some(Feature::Mouse),
            keyboard.then_some(Feature::Keyboard),
        ]
        .into_iter()
        .flatten()
        .collect();
        let mut streams = Streams {
            motion,
            keys: key_rx,
            replies,
            enabled,
        };
        let worker = status.clone();
        let result = thread::Builder::new()
            .name("mac-mirror-ble".into())
            .spawn(move || {
                if unsafe { RoInitialize(RO_INIT_MULTITHREADED) }.is_err() {
                    worker.set(6);
                    return;
                }
                if let Ok(runtime) = tokio::runtime::Builder::new_current_thread()
                    .enable_time()
                    .build()
                {
                    runtime.block_on(async {
                        while streams.motion.has_changed().is_ok() {
                            if let Err(error) =
                                advertise(&channel, &worker, &mut streams, &path).await
                            {
                                log::warn!(
                                    "Bluetooth input service unavailable: {}",
                                    error.code().0
                                );
                                worker.set(6);
                            }
                            if streams.motion.has_changed().is_err() {
                                break;
                            }
                            sleep(Duration::from_secs(5)).await;
                        }
                    });
                }
                worker.set(6);
                unsafe { RoUninitialize() };
            });
        if result.is_err() {
            status.set(6);
        }
        Self {
            latest,
            keys,
            confirmed,
        }
    }

    pub fn confirm(&self, nonce: u64) {
        let _ = self.confirmed.try_send(nonce);
    }

    pub fn publish_key(
        &self,
        transfer: u64,
        sequence: u64,
        previous: Option<u64>,
        event: KeyboardEvent,
    ) {
        let _ = self.keys.try_send(KeyUpdate {
            transfer,
            sequence,
            previous,
            event,
            queued: Instant::now(),
        });
    }

    pub fn publish(&self, transfer: u64, sequence: u64, time: u32, total: Total) {
        self.latest.send_replace(Some(Update {
            transfer,
            sequence,
            time,
            total,
        }));
    }
}

struct Advertising(GattServiceProvider);

impl Drop for Advertising {
    fn drop(&mut self) {
        let _ = self.0.StopAdvertising();
    }
}

fn started(state: GattServiceProviderAdvertisementStatus) -> bool {
    matches!(
        state,
        GattServiceProviderAdvertisementStatus::Started
            | GattServiceProviderAdvertisementStatus::StartedWithoutAllAdvertisementData
    )
}

async fn wait_for_advertisement(
    mut read: impl FnMut() -> Result<GattServiceProviderAdvertisementStatus>,
) -> Result<bool> {
    for _ in 0..40 {
        if started(read()?) {
            return Ok(true);
        }
        sleep(Duration::from_millis(50)).await;
    }
    Ok(started(read()?))
}

async fn advertise(
    channel: &Channel,
    status: &Status,
    streams: &mut Streams,
    path: &ReplyPath,
) -> Result<()> {
    let service = GattServiceProvider::CreateAsync(GUID::from_u128(channel.service))?.await?;
    if service.Error()? != BluetoothError::Success {
        status.set(6);
        return Ok(());
    }
    let provider = service.ServiceProvider()?;
    let mouse = streams.enabled.contains(&Feature::Mouse);
    let mut replies = mouse;
    let characteristic = loop {
        let params = GattLocalCharacteristicParameters::new()?;
        let mut properties = GattCharacteristicProperties::Notify;
        if replies {
            properties |= GattCharacteristicProperties::WriteWithoutResponse;
        }
        params.SetCharacteristicProperties(properties)?;
        let created = provider
            .Service()?
            .CreateCharacteristicAsync(GUID::from_u128(CHARACTERISTIC), &params)?
            .await?;
        if created.Error()? == BluetoothError::Success {
            break created.Characteristic()?;
        }
        if !replies {
            status.set(6);
            return Ok(());
        }
        replies = false;
    };
    let _writes = replies
        .then(|| Writes::listen(&characteristic, path.clone(), status.clone()).ok())
        .flatten();
    if mouse && _writes.is_none() {
        log::warn!("Bluetooth handoff feedback unavailable, keeping TCP handoffs");
    }
    let options = GattServiceProviderAdvertisingParameters::new()?;
    options.SetIsConnectable(true)?;
    options.SetIsDiscoverable(true)?;
    if streams.motion.has_changed().is_err() {
        return Ok(());
    }
    provider.StartAdvertisingWithParameters(&options)?;
    let advertising = Advertising(provider);
    if !wait_for_advertisement(|| advertising.0.AdvertisementStatus()).await? {
        status.set(6);
        return Ok(());
    }
    status.set(1);
    let mut subscribed = None;
    let mut challenges = Vec::new();
    let mut retry = Instant::now();
    loop {
        if !started(advertising.0.AdvertisementStatus()?) {
            status.set(6);
            return Ok(());
        }
        let clients = characteristic.SubscribedClients()?;
        if clients.Size()? != 1 {
            subscribed = None;
            status.set(1);
            if streams.motion.has_changed().is_err() {
                return Ok(());
            }
            sleep(Duration::from_millis(250)).await;
            continue;
        }
        let client = clients.GetAt(0)?;
        let device = client.Session()?.DeviceId()?.Id()?;
        if subscribed.as_ref() != Some(&device) {
            subscribed = Some(device);
            status.set(7);
            streams.reset();
            challenges.clear();
            for &feature in &streams.enabled {
                let nonce = rand::random::<u64>() & !1 | u64::from(feature == Feature::Keyboard);
                challenges.push((feature, nonce));
            }
            retry = Instant::now();
        }
        if usize::from(client.MaxNotificationSize()?) < SIZE {
            subscribed = None;
            status.set(5);
            if streams.motion.has_changed().is_err() {
                return Ok(());
            }
            sleep(Duration::from_millis(500)).await;
            continue;
        }
        if streams.motion.has_changed().is_err() {
            return Ok(());
        }
        if Instant::now() >= retry {
            for &(feature, nonce) in &challenges {
                if !status.ready(feature)
                    && !matches!(
                        timeout(
                            Duration::from_secs(1),
                            notify(&characteristic, &client, &channel.challenge(feature, nonce))
                        )
                        .await,
                        Ok(Ok(true))
                    )
                {
                    status.set(6);
                    return Ok(());
                }
            }
            retry = Instant::now() + Duration::from_secs(2);
        }
        let (packet, counter) = tokio::select! {
            reply = streams.replies.recv() => {
                let Some(nonce) = reply else { return Ok(()) };
                if let Some(&(feature, _)) = challenges.iter().find(|(_, value)| *value == nonce) {
                    status.confirm(feature);
                }
                continue;
            }
            key = streams.keys.recv() => {
                let Some(key) = key else { return Ok(()) };
                if !status.ready(Feature::Keyboard) || key.queued.elapsed() > Duration::from_millis(100) {
                    continue;
                }
                (channel.seal_key(key.transfer, key.sequence, key.previous, key.event), Counter::BluetoothKeysSent)
            }
            result = streams.motion.changed() => {
                if result.is_err() { return Ok(()) }
                let Some(update) = *streams.motion.borrow_and_update() else {continue};
                if !status.ready(Feature::Mouse) { continue; }
                (channel.seal(update.transfer, update.sequence, update.time, update.total), Counter::BluetoothSent)
            }
            _ = sleep(Duration::from_millis(500)) => continue,
        };
        let Some(packet) = packet else { continue };
        let started_at = Instant::now();
        match timeout(
            Duration::from_millis(500),
            notify(&characteristic, &client, &packet),
        )
        .await
        {
            Ok(Ok(true)) => diagnostics::count(counter),
            _ => {
                status.set(6);
                return Ok(());
            }
        }
        if let Some(remaining) = Duration::from_millis(6).checked_sub(started_at.elapsed()) {
            thread::sleep(remaining);
        }
    }
}

async fn notify(
    characteristic: &GattLocalCharacteristic,
    client: &::windows::Devices::Bluetooth::GenericAttributeProfile::GattSubscribedClient,
    packet: &[u8],
) -> Result<bool> {
    let writer = DataWriter::new()?;
    writer.WriteBytes(packet)?;
    let result = characteristic
        .NotifyValueForSubscribedClientAsync(&writer.DetachBuffer()?, client)?
        .await?;
    Ok(result.Status()? == GattCommunicationStatus::Success)
}

#[cfg(test)]
mod tests {
    use super::*;
    use GattServiceProviderAdvertisementStatus as State;

    #[test]
    fn key_backlog_is_bounded_and_never_replaces_earlier_keys() {
        let (keys, mut rx) = mpsc::channel(2);
        let radio = Radio {
            keys,
            latest: watch::channel(None).0,
            confirmed: mpsc::channel(1).0,
        };
        for sequence in 1..=4 {
            radio.publish_key(
                1,
                sequence,
                None,
                KeyboardEvent::Key {
                    time: 0,
                    key: 42,
                    state: 1,
                },
            );
        }
        assert_eq!(rx.try_recv().unwrap().sequence, 1);
        assert_eq!(rx.try_recv().unwrap().sequence, 2);
        assert!(rx.is_empty());
    }

    #[tokio::test(start_paused = true)]
    async fn startup_allows_the_initial_aborted_status_to_settle() {
        let mut states = [State::Aborted, State::Created, State::Started].into_iter();
        assert!(
            wait_for_advertisement(|| Ok(states.next().unwrap()))
                .await
                .unwrap()
        );
        assert!(!started(State::Stopped));
        assert!(started(State::StartedWithoutAllAdvertisementData));
    }

    #[tokio::test(start_paused = true)]
    async fn permanent_failure_allows_a_bounded_retry() {
        let start = tokio::time::Instant::now();
        assert!(!wait_for_advertisement(|| Ok(State::Aborted)).await.unwrap());
        assert_eq!(start.elapsed(), Duration::from_secs(2));
    }
}
