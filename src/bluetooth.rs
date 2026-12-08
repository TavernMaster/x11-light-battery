use std::{
    cell::Cell,
    sync::mpsc::{self, Receiver, RecvTimeoutError},
    time::{Duration, Instant},
};

use anyhow::{Context, Result, bail, ensure};
use windows::{
    Devices::{
        Bluetooth::{
            BluetoothCacheMode, BluetoothConnectionStatus, BluetoothLEDevice,
            GenericAttributeProfile::{
                GattCharacteristic, GattClientCharacteristicConfigurationDescriptorValue,
                GattCommunicationStatus, GattDeviceService, GattValueChangedEventArgs,
                GattWriteOption,
            },
        },
        Enumeration::DeviceInformation,
    },
    Foundation::TypedEventHandler,
    Storage::Streams::{DataReader, DataWriter},
    Win32::System::WinRT::{RO_INIT_MULTITHREADED, RoInitialize, RoUninitialize},
    core::GUID,
};

use crate::{
    Mouse,
    protocol::{self, Battery, Light, PROFILE_REQUEST},
};

const ANSWER_TIMEOUT: Duration = Duration::from_secs(4);

pub struct Runtime;

impl Runtime {
    pub fn initialize() -> Result<Self> {
        // The console thread owns this MTA initialization and its matching cleanup.
        unsafe { RoInitialize(RO_INIT_MULTITHREADED)? };
        Ok(Self)
    }
}

impl Drop for Runtime {
    fn drop(&mut self) {
        unsafe { RoUninitialize() };
    }
}

pub struct Bluetooth {
    tx: GattCharacteristic,
    rx: GattCharacteristic,
    token: i64,
    inbox: Receiver<Vec<u8>>,
    _service: GattDeviceService,
    device: BluetoothLEDevice,
    pending_battery: Cell<Option<Battery>>,
}

impl Bluetooth {
    pub fn connect() -> Result<Option<Self>> {
        let filter = BluetoothLEDevice::GetDeviceSelectorFromConnectionStatus(
            BluetoothConnectionStatus::Connected,
        )?;
        let devices = DeviceInformation::FindAllAsyncAqsFilter(&filter)?.join()?;
        for info in devices {
            let name: String = info
                .Name()?
                .to_string()
                .chars()
                .filter(char::is_ascii_alphanumeric)
                .map(|c| c.to_ascii_lowercase())
                .collect();
            if matches!(name.as_str(), "x11mouse" | "x11mouse1" | "x11mouse2") {
                return Self::open(BluetoothLEDevice::FromIdAsync(&info.Id()?)?.join()?).map(Some);
            }
        }
        Ok(None)
    }

    fn open(device: BluetoothLEDevice) -> Result<Self> {
        let services = device
            .GetGattServicesForUuidWithCacheModeAsync(
                bluetooth_uuid(0xfee0),
                BluetoothCacheMode::Uncached,
            )?
            .join()?;
        check_gatt(services.Status()?, "discover X11 Bluetooth service")?;
        let service = services
            .Services()?
            .GetAt(0)
            .context("Bluetooth service FEE0 is missing")?;
        let tx = Self::characteristic(&service, 0xfee3)?;
        let rx = Self::characteristic(&service, 0xfee4)?;
        let (sender, inbox) = mpsc::sync_channel(32);
        let token = rx.ValueChanged(&TypedEventHandler::<
            GattCharacteristic,
            GattValueChangedEventArgs,
        >::new(move |_, args| {
            if let Some(args) = args.as_ref() {
                let buffer = args.CharacteristicValue()?;
                let reader = DataReader::FromBuffer(&buffer)?;
                let mut bytes = vec![0; reader.UnconsumedBufferLength()? as usize];
                reader.ReadBytes(&mut bytes)?;
                let _ = sender.try_send(bytes);
            }
            Ok(())
        }))?;
        let link = Self {
            tx,
            rx,
            token,
            inbox,
            _service: service,
            device,
            pending_battery: Cell::new(None),
        };
        let status = link
            .rx
            .WriteClientCharacteristicConfigurationDescriptorAsync(
                GattClientCharacteristicConfigurationDescriptorValue::Notify,
            )?
            .join()?;
        check_gatt(status, "subscribe to X11 Bluetooth notifications")?;
        Ok(link)
    }

    fn characteristic(service: &GattDeviceService, id: u16) -> Result<GattCharacteristic> {
        let result = service
            .GetCharacteristicsForUuidAsync(bluetooth_uuid(id))?
            .join()?;
        check_gatt(result.Status()?, "discover X11 Bluetooth characteristic")?;
        result
            .Characteristics()?
            .GetAt(0)
            .with_context(|| format!("Bluetooth characteristic {id:04X} is missing"))
    }

    fn exchange<T>(&self, packet: &[u8], parse: impl Fn(&[u8]) -> Option<T>) -> Result<T> {
        // Replies can be duplicated. Discard notifications left over from earlier requests.
        while let Ok(bytes) = self.inbox.try_recv() {
            if let Some(battery) = protocol::bluetooth_battery(&bytes) {
                self.pending_battery.set(Some(battery));
            }
        }
        let writer = DataWriter::new()?;
        writer.WriteBytes(packet)?;
        let buffer = writer.DetachBuffer()?;
        let status = self
            .tx
            .WriteValueWithResultAndOptionAsync(&buffer, GattWriteOption::WriteWithResponse)?
            .join()?
            .Status()?;
        check_gatt(status, "send X11 Bluetooth command")?;
        self.wait_for(ANSWER_TIMEOUT, parse)?
            .context("mouse did not answer the Bluetooth command")
    }

    fn wait_for<T>(
        &self,
        timeout: Duration,
        parse: impl Fn(&[u8]) -> Option<T>,
    ) -> Result<Option<T>> {
        let deadline = Instant::now() + timeout;
        while let Some(remaining) = deadline.checked_duration_since(Instant::now()) {
            match self.inbox.recv_timeout(remaining) {
                Ok(bytes) => {
                    if let Some(value) = parse(&bytes) {
                        return Ok(Some(value));
                    }
                    if let Some(battery) = protocol::bluetooth_battery(&bytes) {
                        self.pending_battery.set(Some(battery));
                    }
                }
                Err(RecvTimeoutError::Timeout) => break,
                Err(RecvTimeoutError::Disconnected) => bail!("Bluetooth notifications stopped"),
            }
        }
        Ok(None)
    }
}

impl Mouse for Bluetooth {
    fn next_battery(&mut self, timeout: Duration) -> Result<Option<Battery>> {
        if let Some(battery) = self.pending_battery.take() {
            return Ok(Some(battery));
        }
        if self.device.ConnectionStatus()? != BluetoothConnectionStatus::Connected {
            bail!("X11 Bluetooth disconnected");
        }
        self.wait_for(timeout, protocol::bluetooth_battery)
    }

    fn read_light(&self) -> Result<Light> {
        self.exchange(
            &[PROFILE_REQUEST, 8, 0, 0, 0, 0, 0, 0],
            Light::from_bluetooth_profile,
        )
        .context("read current lighting over Bluetooth")
    }

    fn write_light(&self, light: Light) -> Result<()> {
        let status = self
            .exchange(&light.packet(), protocol::light_ack)
            .context("set lighting over Bluetooth")?;
        ensure!(
            status == 0,
            "mouse refused lighting change (status {status:#04x})"
        );
        Ok(())
    }
}

impl Drop for Bluetooth {
    fn drop(&mut self) {
        let _ = self.rx.RemoveValueChanged(self.token);
    }
}

fn bluetooth_uuid(value: u16) -> GUID {
    GUID::from_u128(0x0000_0000_0000_1000_8000_0080_5f9b_34fb | (u128::from(value) << 96))
}

fn check_gatt(status: GattCommunicationStatus, operation: &str) -> Result<()> {
    ensure!(
        status == GattCommunicationStatus::Success,
        "{operation}: GATT status {}",
        status.0
    );
    Ok(())
}
