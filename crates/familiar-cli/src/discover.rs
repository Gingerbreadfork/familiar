use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::mpsc::{self, Receiver};
use std::time::Duration;

use anyhow::{Context, Result, bail};
use hidpp::features::info;
use hidpp::{DIRECT, Device, Exchange, Incoming, Link, Policy, TOOL_SWIDS, receiver};
use hidpp_hidraw::{BUS_USB, Hidraw, HidrawInfo};

/// One HID++ endpoint and the devices that answered on it.
pub struct Endpoint {
    pub info: HidrawInfo,
    pub link: Arc<Link>,
    pub events: Receiver<Incoming>,
    pub devices: Vec<Found>,
}

impl Endpoint {
    pub fn is_receiver(&self) -> bool {
        self.info.bus == BUS_USB && receiver::is_receiver(self.info.product)
    }
}

#[derive(Clone)]
pub struct Found {
    pub index: u8,
    pub protocol: (u8, u8),
    /// A mouse or trackball, or a device that does not say what it is.
    pub pointer: bool,
}

impl Found {
    /// A HID++ 2.0 device that commands act on: the one at `index` when it
    /// is given, whatever it is, and otherwise only a mouse.
    pub fn wanted(&self, index: Option<u8>) -> bool {
        self.protocol.0 >= 2 && index.map_or(self.pointer, |i| i == self.index)
    }
}

const PROBE_TIMEOUT: Duration = Duration::from_millis(400);

pub fn open(info: HidrawInfo) -> Result<Endpoint> {
    let transport = Hidraw::open(&info).with_context(|| format!("opening {}", info.path.display()))?;
    let (tx, events) = mpsc::channel();
    let link = Link::new(Box::new(transport), TOOL_SWIDS, move |i| {
        let _ = tx.send(i);
    })?
    .with_timeout(PROBE_TIMEOUT);
    let link = Arc::new(link);
    let indices: Vec<u8> = if info.bus == BUS_USB && receiver::is_receiver(info.product) {
        receiver::SLOTS.collect()
    } else {
        vec![DIRECT]
    };
    let devices = indices
        .into_iter()
        .filter_map(|index| {
            let mut dev = Device::new(link.clone() as Arc<dyn Exchange>, index);
            let protocol = dev.ping().ok()?;
            // Asked twice before giving up, so one lost reply does not make a keyboard a mouse.
            let pointer =
                protocol.0 < 2 || info::is_pointer(&mut dev).or_else(|_| info::is_pointer(&mut dev)).unwrap_or(true);
            Some(Found { index, protocol, pointer })
        })
        .collect();
    let mut link = Arc::try_unwrap(link).unwrap_or_else(|_| unreachable!("probe devices are dropped"));
    link.set_timeout(Duration::from_secs(2));
    Ok(Endpoint { info, link: Arc::new(link), events, devices })
}

/// The hidraw nodes to talk to: the one at `path`, or every Logitech HID++ one.
fn nodes(path: Option<&Path>) -> Result<Vec<HidrawInfo>> {
    let infos = match path {
        Some(p) => vec![hidpp_hidraw::info(p).with_context(|| format!("{} is not a hidraw node", p.display()))?],
        None => hidpp_hidraw::enumerate().context("listing hidraw devices")?,
    };
    if infos.is_empty() {
        bail!("no Logitech HID++ device found; is the receiver plugged in and is /dev/hidraw* readable?");
    }
    Ok(infos)
}

pub fn endpoints(path: Option<&Path>) -> Result<Vec<Endpoint>> {
    nodes(path)?.into_iter().map(open).collect()
}

/// Every endpoint that opens, and why each of the others did not, for
/// commands that act on all of them and should not stop at the first failure.
pub fn endpoints_that_open(path: Option<&Path>) -> Result<(Vec<Endpoint>, Vec<anyhow::Error>)> {
    let mut opened = Vec::new();
    let mut failed = Vec::new();
    for info in nodes(path)? {
        match open(info) {
            Ok(ep) => opened.push(ep),
            Err(e) => failed.push(e),
        }
    }
    Ok((opened, failed))
}

pub struct Selected {
    pub path: PathBuf,
    pub device: Device,
    pub events: Receiver<Incoming>,
}

/// Picks the device to act on: the requested index, or the first HID++ 2.0
/// mouse found. Where several devices have the requested index, a mouse wins.
pub fn select(path: Option<&Path>, index: Option<u8>, policy: Policy) -> Result<Selected> {
    let mut found: Vec<(Endpoint, Found)> = Vec::new();
    for ep in endpoints(path)? {
        if let Some(d) = ep.devices.iter().find(|d| d.wanted(index)).cloned() {
            found.push((ep, d));
        }
    }
    let at = found.iter().position(|(_, d)| d.pointer).unwrap_or(0);
    if at < found.len() {
        let (ep, d) = found.swap_remove(at);
        let device = Device::new(ep.link.clone() as Arc<dyn Exchange>, d.index).with_policy(policy);
        return Ok(Selected { path: ep.info.path.clone(), device, events: ep.events });
    }
    match index {
        Some(i) => bail!("no HID++ 2.0 device answered at index {i}; it may be asleep, so move the mouse and retry"),
        None => bail!(
            "no HID++ 2.0 mouse answered; it may be asleep, so move the mouse and retry. \
             `familiar list` shows what did answer, and --device picks one by index"
        ),
    }
}
