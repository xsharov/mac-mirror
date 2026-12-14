use std::{
    sync::{
        Arc,
        atomic::{AtomicU64, Ordering},
    },
    thread,
    time::Duration,
};

use ::windows::{
    Devices::Bluetooth::{
        BluetoothError,
        GenericAttributeProfile::{
            GattCharacteristicProperties, GattCommunicationStatus, GattLocalCharacteristic,
            GattLocalCharacteristicParameters, GattServiceProvider,
            GattServiceProviderAdvertisementStatus, GattServiceProviderAdvertisingParameters,
        },
    },
    Storage::Streams::DataWriter,
    Win32::System::WinRT::{RO_INIT_MULTITHREADED, RoInitialize, RoUninitialize},
    core::{GUID, Result},
};
use tokio::{
    sync::watch,
    time::{sleep, timeout},
};

use super::{
    Channel, Status, Total,
    packet::{CHARACTERISTIC, SIZE},
};
use crate::diagnostics::{self, Counter};

#[derive(Clone, Copy)]
struct Update {
    transfer: u64,
    sequence: u64,
    time: u32,
    total: Total,
}

pub(super) struct Radio {
    latest: watch::Sender<Option<Update>>,
    confirmed: Arc<AtomicU64>,
}

impl Radio {
    pub fn start(channel: Channel, status: Status) -> Self {
        let (latest, mut rx) = watch::channel(None);
        let confirmed = Arc::new(AtomicU64::default());
        let reply = confirmed.clone();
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
                        while rx.has_changed().is_ok() {
                            if let Err(error) = advertise(&channel, &worker, &mut rx, &reply).await
                            {
                                log::warn!(
                                    "Bluetooth mouse service unavailable: {}",
                                    error.code().0
                                );
                                worker.set(6);
                            }
                            if rx.has_changed().is_err() {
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
        Self { latest, confirmed }
    }

    pub fn confirm(&self, nonce: u64) {
        self.confirmed.store(nonce, Ordering::Release);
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
    rx: &mut watch::Receiver<Option<Update>>,
    reply: &AtomicU64,
) -> Result<()> {
    let service = GattServiceProvider::CreateAsync(GUID::from_u128(channel.service))?.await?;
    if service.Error()? != BluetoothError::Success {
        status.set(6);
        return Ok(());
    }
    let provider = service.ServiceProvider()?;
    let params = GattLocalCharacteristicParameters::new()?;
    params.SetCharacteristicProperties(GattCharacteristicProperties::Notify)?;
    let created = provider
        .Service()?
        .CreateCharacteristicAsync(GUID::from_u128(CHARACTERISTIC), &params)?
        .await?;
    if created.Error()? != BluetoothError::Success {
        status.set(6);
        return Ok(());
    }
    let motion = created.Characteristic()?;
    let options = GattServiceProviderAdvertisingParameters::new()?;
    options.SetIsConnectable(true)?;
    options.SetIsDiscoverable(true)?;
    if rx.has_changed().is_err() {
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
    let mut nonce = 0;
    loop {
        if !started(advertising.0.AdvertisementStatus()?) {
            status.set(6);
            return Ok(());
        }
        let clients = motion.SubscribedClients()?;
        if clients.Size()? != 1 {
            subscribed = None;
            status.set(1);
            if rx.has_changed().is_err() {
                return Ok(());
            }
            sleep(Duration::from_millis(250)).await;
            continue;
        }
        let client = clients.GetAt(0)?;
        let device = client.Session()?.DeviceId()?.Id()?;
        if subscribed.as_ref() != Some(&device) {
            subscribed = Some(device);
            nonce = rand::random::<u64>().max(1);
            reply.store(0, Ordering::Release);
            rx.borrow_and_update();
        }
        if usize::from(client.MaxNotificationSize()?) < SIZE {
            status.set(5);
            if rx.has_changed().is_err() {
                return Ok(());
            }
            sleep(Duration::from_millis(500)).await;
            continue;
        }
        if reply.load(Ordering::Acquire) != nonce {
            if rx.has_changed().is_err() {
                return Ok(());
            }
            rx.borrow_and_update();
            status.set(7);
            if !matches!(
                timeout(
                    Duration::from_secs(1),
                    notify(&motion, &client, &channel.challenge(nonce))
                )
                .await,
                Ok(Ok(true))
            ) {
                status.set(6);
                return Ok(());
            }
            sleep(Duration::from_millis(300)).await;
            continue;
        }
        status.set(Status::CONNECTED);
        match timeout(Duration::from_millis(500), rx.changed()).await {
            Err(_) => continue,
            Ok(Err(_)) => return Ok(()),
            Ok(Ok(())) => {}
        }
        let Some(update) = *rx.borrow_and_update() else {
            continue;
        };
        if let Some(packet) =
            channel.seal(update.transfer, update.sequence, update.time, update.total)
        {
            let delivered = timeout(
                Duration::from_millis(500),
                notify(&motion, &client, &packet),
            )
            .await;
            match delivered {
                Ok(Ok(true)) => diagnostics::count(Counter::BluetoothSent),
                _ => {
                    status.set(6);
                    return Ok(());
                }
            }
        }
        sleep(Duration::from_millis(5)).await;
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
