use std::{
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
        mpsc::{self, Receiver as Inbox, RecvTimeoutError, Sender, SyncSender},
    },
    thread,
    time::{Duration, Instant},
};

use anyhow::{Context, Result, bail};

use crate::{
    Mouse,
    ajazz::AjazzReceiver,
    bluetooth::Bluetooth,
    protocol::{Battery, BatteryFilter},
    receiver::Receiver,
};

const SEARCH_WINDOW: Duration = Duration::from_secs(12);
const READ_POLL: Duration = Duration::from_millis(150);
const SCAN_RETRY: Duration = Duration::from_millis(500);

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Link {
    Wired,
    Bluetooth,
    Receiver,
    AjazzReceiver,
}

impl Link {
    pub fn name(self) -> &'static str {
        match self {
            Self::Wired => "USB cable",
            Self::Bluetooth => "Bluetooth",
            Self::Receiver => "USB receiver",
            Self::AjazzReceiver => "Ajazz AJ159 Apex (2.4 GHz)",
        }
    }

    fn connect(self, read_only: bool) -> Result<Option<Box<dyn Mouse>>> {
        Ok(match self {
            Self::Bluetooth => Bluetooth::connect()?.map(|mouse| Box::new(mouse) as Box<dyn Mouse>),
            Self::Receiver | Self::Wired => Receiver::connect(read_only, self == Self::Wired)?
                .map(|mouse| Box::new(mouse) as Box<dyn Mouse>),
            Self::AjazzReceiver => {
                AjazzReceiver::connect()?.map(|mouse| Box::new(mouse) as Box<dyn Mouse>)
            }
        })
    }
}

pub struct Connection {
    pub link: Link,
    pub mouse: Box<dyn Mouse>,
    pub battery: Battery,
    pub filter: BatteryFilter,
}

type ProbeResult = (Link, Result<Connection>);

struct Request {
    results: Sender<ProbeResult>,
    cancelled: Arc<AtomicBool>,
    deadline: Instant,
}

impl Request {
    fn remaining(&self) -> Option<Duration> {
        if self.cancelled.load(Ordering::Relaxed) {
            return None;
        }
        self.deadline.checked_duration_since(Instant::now())
    }
}

pub struct Discovery {
    workers: Vec<SyncSender<Request>>,
}

impl Discovery {
    pub fn new(links: &[Link], read_only: bool) -> Result<Self> {
        let mut workers = Vec::new();
        for &link in links {
            let (send, receive) = mpsc::sync_channel::<Request>(1);
            // Reuse a worker for each transport. A slow OS Bluetooth call cannot stall USB or spawn more workers.
            thread::Builder::new()
                .name(format!("{} discovery", link.name()))
                .spawn(move || {
                    #[cfg(windows)]
                    let runtime =
                        (link == Link::Bluetooth).then(crate::bluetooth::Runtime::initialize);
                    while let Ok(request) = receive.recv() {
                        #[cfg(windows)]
                        if let Some(Err(error)) = &runtime {
                            let _ = request.results.send((
                                link,
                                Err(anyhow::anyhow!("initialize Windows Bluetooth: {error:#}")),
                            ));
                            continue;
                        }
                        let result = probe(link, &request, read_only);
                        let _ = request.results.send((link, result));
                    }
                })
                .context("start mouse discovery")?;
            workers.push(send);
        }
        Ok(Self { workers })
    }

    pub fn find(
        &self,
        require_lighting: bool,
        mut stop: impl FnMut() -> Result<bool>,
    ) -> Result<Option<Connection>> {
        let (send, results) = mpsc::channel();
        let deadline = Instant::now() + SEARCH_WINDOW;
        let scan = Scan {
            results,
            cancelled: Arc::new(AtomicBool::new(false)),
        };
        for worker in &self.workers {
            let _ = worker.try_send(Request {
                results: send.clone(),
                cancelled: Arc::clone(&scan.cancelled),
                deadline,
            });
        }
        drop(send);
        let mut errors = Vec::new();
        let receive_until = deadline + READ_POLL;
        while let Some(remaining) = receive_until.checked_duration_since(Instant::now()) {
            if stop()? {
                return Ok(None);
            }
            match scan.results.recv_timeout(remaining.min(READ_POLL)) {
                Ok((_, Ok(connection))) => {
                    if !require_lighting || connection.mouse.supports_lighting() {
                        return Ok(Some(connection));
                    }
                }
                Ok((link, Err(error))) => errors.push(format!("{}: {error:#}", link.name())),
                Err(RecvTimeoutError::Timeout) => {}
                Err(RecvTimeoutError::Disconnected) => break,
            }
        }
        if errors.is_empty() {
            bail!("Waiting for a mouse battery report");
        }
        bail!("{}", errors.join(". "));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::protocol::Light;

    struct TestMouse(bool);

    impl Mouse for TestMouse {
        fn next_battery(&mut self, _: Duration) -> Result<Option<Battery>> {
            unreachable!()
        }
        fn supports_lighting(&self) -> bool {
            self.0
        }
        fn read_light(&self) -> Result<Light> {
            unreachable!()
        }
        fn write_light(&self, _: Light) -> Result<()> {
            unreachable!()
        }
    }

    #[test]
    fn ready_receiver_is_selected_without_waiting_for_other_transports() {
        let (blocked, _slow_worker) = mpsc::sync_channel(1);
        let (ready, fast_worker) = mpsc::sync_channel::<Request>(1);
        let discovery = Discovery {
            workers: vec![blocked, ready],
        };
        let worker = thread::spawn(move || {
            let request = fast_worker.recv().unwrap();
            let battery = Battery {
                percent: 42,
                external_power: false,
            };
            let connection = Connection {
                link: Link::Receiver,
                mouse: Box::new(TestMouse(true)),
                battery,
                filter: BatteryFilter::default(),
            };
            request
                .results
                .send((Link::Receiver, Ok(connection)))
                .unwrap();
        });
        let started = Instant::now();
        let selected = discovery.find(false, || Ok(false)).unwrap().unwrap();
        assert!(selected.link == Link::Receiver);
        assert_eq!(selected.battery.percent, 42);
        assert!(started.elapsed() < Duration::from_secs(2));
        worker.join().unwrap();
        let stopped = _slow_worker.try_recv().unwrap();
        assert!(stopped.remaining().is_none());
    }

    #[test]
    fn skips_battery_only_mouse_when_restoring_lighting() {
        let (send, receive) = mpsc::sync_channel::<Request>(1);
        let discovery = Discovery {
            workers: vec![send],
        };
        let worker = thread::spawn(move || {
            let request = receive.recv().unwrap();
            for (link, lighting) in [(Link::AjazzReceiver, false), (Link::Receiver, true)] {
                let connection = Connection {
                    link,
                    mouse: Box::new(TestMouse(lighting)),
                    battery: Battery {
                        percent: 42,
                        external_power: false,
                    },
                    filter: BatteryFilter::default(),
                };
                request.results.send((link, Ok(connection))).unwrap();
            }
        });
        let selected = discovery.find(true, || Ok(false)).unwrap().unwrap();
        assert!(selected.link == Link::Receiver);
        worker.join().unwrap();
    }
}

struct Scan {
    results: Inbox<ProbeResult>,
    cancelled: Arc<AtomicBool>,
}

impl Drop for Scan {
    fn drop(&mut self) {
        self.cancelled.store(true, Ordering::Relaxed);
    }
}

fn probe(link: Link, request: &Request, read_only: bool) -> Result<Connection> {
    let mut last_error = None;
    while request.remaining().is_some() {
        match link.connect(read_only) {
            Ok(Some(mut mouse)) => {
                let mut filter = BatteryFilter::default();
                while let Some(remaining) = request.remaining() {
                    match mouse.next_battery(remaining.min(READ_POLL)) {
                        Ok(Some(battery)) if filter.accept(battery) => {
                            return Ok(Connection {
                                link,
                                mouse,
                                battery,
                                filter,
                            });
                        }
                        Ok(_) => {}
                        Err(error) => {
                            last_error = Some(error);
                            break;
                        }
                    }
                }
            }
            Ok(None) => {}
            Err(error) => last_error = Some(error),
        }
        if let Some(remaining) = request.remaining() {
            thread::sleep(remaining.min(SCAN_RETRY));
        }
    }
    if let Some(error) = last_error {
        return Err(error);
    }
    bail!("no battery report");
}
