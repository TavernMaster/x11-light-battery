use std::{
    cell::Cell,
    sync::mpsc::{self, Receiver, RecvTimeoutError},
    time::{Duration, Instant},
};

use anyhow::{Context, Result, bail, ensure};
use bluer::{Session, Uuid, gatt::remote::Characteristic};
use futures_util::{StreamExt, pin_mut};
use tokio::{runtime::Runtime, time::timeout};

use crate::{
    Mouse,
    protocol::{self, Battery, Light, PROFILE_REQUEST},
};

const DEADLINE: Duration = Duration::from_secs(4);

pub struct Bluetooth {
    runtime: Runtime,
    _session: Session,
    tx: Characteristic,
    inbox: Receiver<Vec<u8>>,
    pending_battery: Cell<Option<Battery>>,
}

impl Bluetooth {
    pub fn connect() -> Result<Option<Self>> {
        let runtime = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(1)
            .enable_all()
            .build()?;
        let Some((session, tx, inbox)) =
            runtime.block_on(async { timeout(DEADLINE, Self::discover()).await })??
        else {
            return Ok(None);
        };
        Ok(Some(Self {
            runtime,
            _session: session,
            tx,
            inbox,
            pending_battery: Cell::new(None),
        }))
    }

    async fn discover() -> Result<Option<(Session, Characteristic, Receiver<Vec<u8>>)>> {
        let session = Session::new().await.context("connect to BlueZ")?;
        for adapter in session.adapter_names().await? {
            let adapter = session.adapter(&adapter)?;
            for address in adapter.device_addresses().await? {
                let device = adapter.device(address)?;
                if !device.is_connected().await.unwrap_or(false) {
                    continue;
                }
                let name: String = device
                    .name()
                    .await?
                    .unwrap_or_default()
                    .chars()
                    .filter(char::is_ascii_alphanumeric)
                    .map(|c| c.to_ascii_lowercase())
                    .collect();
                if !matches!(name.as_str(), "x11mouse" | "x11mouse1" | "x11mouse2") {
                    continue;
                }
                for service in device.services().await? {
                    if service.uuid().await? != uuid(0xfee0) {
                        continue;
                    }
                    let (mut tx, mut rx) = (None, None);
                    for characteristic in service.characteristics().await? {
                        match characteristic.uuid().await? {
                            id if id == uuid(0xfee3) => tx = Some(characteristic),
                            id if id == uuid(0xfee4) => rx = Some(characteristic),
                            _ => {}
                        }
                    }
                    let tx = tx.context("X11 Bluetooth write characteristic is missing")?;
                    let rx = rx.context("X11 Bluetooth notification characteristic is missing")?;
                    let stream = rx.notify().await?;
                    let (send, inbox) = mpsc::sync_channel(32);
                    tokio::spawn(async move {
                        pin_mut!(stream);
                        while let Some(bytes) = stream.next().await {
                            let _ = send.try_send(bytes);
                        }
                    });
                    return Ok(Some((session, tx, inbox)));
                }
                bail!("X11 Bluetooth service is missing");
            }
        }
        Ok(None)
    }

    fn wait_for<T>(&self, wait: Duration, parse: impl Fn(&[u8]) -> Option<T>) -> Result<Option<T>> {
        let end = Instant::now() + wait;
        while let Some(remaining) = end.checked_duration_since(Instant::now()) {
            match self.inbox.recv_timeout(remaining) {
                Ok(bytes) => {
                    if let Some(value) = parse(&bytes) {
                        return Ok(Some(value));
                    }
                    self.note_battery(&bytes);
                }
                Err(RecvTimeoutError::Timeout) => break,
                Err(RecvTimeoutError::Disconnected) => bail!("Bluetooth notifications stopped"),
            }
        }
        Ok(None)
    }

    fn note_battery(&self, bytes: &[u8]) {
        if let Some(battery) = protocol::bluetooth_battery(bytes) {
            self.pending_battery.set(Some(battery));
        }
    }

    fn exchange<T>(&self, packet: &[u8], parse: impl Fn(&[u8]) -> Option<T>) -> Result<T> {
        while let Ok(bytes) = self.inbox.try_recv() {
            self.note_battery(&bytes);
        }
        self.runtime
            .block_on(async { timeout(DEADLINE, self.tx.write(packet)).await })??;
        self.wait_for(DEADLINE, parse)?
            .context("mouse did not answer the Bluetooth command")
    }
}

impl Mouse for Bluetooth {
    fn next_battery(&mut self, timeout: Duration) -> Result<Option<Battery>> {
        if let Some(battery) = self.pending_battery.take() {
            return Ok(Some(battery));
        }
        self.wait_for(timeout, protocol::bluetooth_battery)
    }

    fn read_light(&self) -> Result<Light> {
        self.exchange(
            &[PROFILE_REQUEST, 8, 0, 0, 0, 0, 0, 0],
            Light::from_bluetooth_profile,
        )
    }

    fn write_light(&self, light: Light) -> Result<()> {
        let status = self.exchange(&light.packet(), protocol::light_ack)?;
        ensure!(
            status == 0,
            "mouse refused lighting change (status {status:#04x})"
        );
        Ok(())
    }
}

fn uuid(value: u16) -> Uuid {
    Uuid::from_u128(0x0000_0000_0000_1000_8000_0080_5f9b_34fb | (u128::from(value) << 96))
}
