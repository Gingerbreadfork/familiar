//! One thread per HID++ endpoint. It applies settings whenever a device
//! connects and reports what it sees to the manager.
//!
//! The endpoint's [`Link`] reads in its own thread, so events and commands
//! arrive here on one queue and are never dropped while a request is waiting.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::PathBuf;
use std::sync::mpsc::{self, Receiver};
use std::sync::{Arc, RwLock};
use std::thread;
use std::time::{Duration, Instant};

use familiar_core::actions::Binding;
use familiar_core::config::{Config, Identity};
use familiar_core::diversion::{self, Failures, Handling, Plan};
use familiar_core::gesture::Timing;
use familiar_core::scroll::Wheels;
use familiar_core::settings::{self, DeviceSettings};
use hidpp::features::{battery, dpi, haptic, hires_wheel, hosts, info, reprog, smartshift, thumb_wheel};
use hidpp::{DAEMON_SWIDS, DIRECT, Device, Error, Exchange, Incoming, Link, Packet, Transport, receiver};
use hidpp_hidraw::{BUS_USB, Hidraw, HidrawInfo};
use tokio::sync::{mpsc::UnboundedSender, oneshot};
use tracing::{debug, error, info, warn};

use crate::input::{InputMsg, WheelCounts};

const WIRELESS_STATUS: u16 = 0x1D4B;
const RETRIES: u8 = 4;
const RETRY_DELAY: Duration = Duration::from_millis(300);
/// How long after a connect finishes another notice counts as the same reconnect.
const REPEAT_WINDOW: Duration = Duration::from_millis(500);

pub type Reply<T> = oneshot::Sender<Result<T, String>>;

/// The current channel, and each channel as (channel, paired, name), all from 0.
pub type HostList = (u8, Vec<(u8, bool, String)>);

pub enum Command {
    /// New config and the profile to apply from it. With `force` everything is
    /// written again; without, only what differs from what is in place.
    /// `done` is answered once every online device has it.
    Configure {
        config: Arc<Config>,
        profile: String,
        force: bool,
        done: Option<Reply<()>>,
    },
    /// Another profile of the current config. Only buttons, wheels and gesture
    /// timing are applied, and only where they differ from what is in place.
    Profile {
        profile: String,
        done: Option<Reply<()>>,
    },
    Set {
        index: u8,
        settings: DeviceSettings,
        reply: Reply<DeviceSettings>,
    },
    PlayHaptic {
        index: u8,
        waveform: haptic::Waveform,
        reply: Reply<()>,
    },
    SwitchHost {
        index: u8,
        host: u8,
        reply: Reply<()>,
    },
    Reapply {
        index: u8,
        reply: Reply<DeviceSettings>,
    },
    /// The current channel and every channel's pairing and name.
    Hosts {
        index: u8,
        reply: Reply<HostList>,
    },
    RenameHost {
        index: u8,
        host: u8,
        name: String,
        reply: Reply<String>,
    },
    /// Another endpoint already manages this device; leave it alone.
    Ignore {
        index: u8,
    },
    /// The endpoint that managed an ignored device has lost it; take it up here.
    Resume {
        index: u8,
    },
    /// Something a button asked the device to do.
    Device {
        index: u8,
        action: DeviceAction,
    },
    Shutdown,
}

/// Actions the input engine hands back to the device's worker.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum DeviceAction {
    Haptic(haptic::Waveform),
    Dpi(u16),
    /// Step to the DPI after the current one in this list.
    DpiCycle(Vec<u16>),
    /// Use this DPI until called again with `None`, which restores the previous one.
    DpiShift(Option<u16>),
    SmartShiftToggle,
    /// Easy-Switch channel, numbered from 1.
    Host(u8),
}

/// A clonable way to send commands to a worker.
#[derive(Clone)]
pub struct Sender(mpsc::Sender<Msg>);

impl Sender {
    pub fn device(&self, index: u8, action: DeviceAction) {
        let _ = self.0.send(Msg::Command(Command::Device { index, action }));
    }
}

#[derive(Debug)]
pub enum Update {
    Online {
        endpoint: PathBuf,
        index: u8,
        identity: Identity,
        settings: DeviceSettings,
        errors: Vec<String>,
        /// Time from the connection notice to settings being in place, when
        /// this was a reconnect rather than the daemon starting.
        latency: Option<Duration>,
    },
    Offline {
        endpoint: PathBuf,
        index: u8,
    },
    Battery {
        endpoint: PathBuf,
        index: u8,
        status: battery::Status,
    },
    Settings {
        endpoint: PathBuf,
        index: u8,
        settings: DeviceSettings,
        errors: Vec<String>,
    },
    /// The config was read again and no setting of this device needed
    /// writing. Clients are told what the config asks of it now.
    Unchanged {
        endpoint: PathBuf,
        index: u8,
        errors: Vec<String>,
    },
    /// What could not be applied after a profile switch.
    ButtonErrors {
        endpoint: PathBuf,
        index: u8,
        errors: Vec<String>,
    },
    Gone {
        endpoint: PathBuf,
    },
}

pub(crate) enum Msg {
    Command(Command),
    Link(Incoming),
    Retry { index: u8, attempt: u8, since: Option<Instant> },
}

/// The manager's handle on a running worker.
pub struct Handle {
    tx: mpsc::Sender<Msg>,
    thread: Option<thread::JoinHandle<()>>,
}

impl Handle {
    pub fn send(&self, cmd: Command) {
        let _ = self.tx.send(Msg::Command(cmd));
    }

    pub fn stop(mut self) {
        self.send(Command::Shutdown);
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

struct Slot {
    device: Device,
    cache: settings::Cache,
    /// Leftover diversion from a crashed program has been cleared.
    undiverted: bool,
    identity: Identity,
    features: HashMap<u8, u16>,
    controls: Vec<reprog::Control>,
    /// How each bound control is handled now.
    plan: Plan,
    /// The profile values `plan` and the input engine were last given.
    applied: Option<Resolved>,
    /// Bindings and wheel modes the device could not take.
    button_errors: Vec<String>,
    /// A write for `plan` or a wheel may not have arrived, so the next reload
    /// or profile switch writes them again even if nothing else changed.
    unsettled: bool,
    /// The config's settings for this device that were last made sure of.
    wanted: Option<DeviceSettings>,
    counts: WheelCounts,
    /// The wheel mode from before we took the wheel over, to put back after.
    wheel_before: Option<hires_wheel::Mode>,
    thumb_diverted: bool,
    /// The DPI to go back to when a DPI shift ends.
    dpi_before_shift: Option<u16>,
    online: bool,
    ignored: bool,
    /// When the last connect finished.
    settled: Option<Instant>,
    /// The settings and errors last reported to the manager.
    reported: Option<(DeviceSettings, Vec<String>)>,
    /// Whether the battery has been read since the device last came online.
    battery_seen: bool,
}

/// Feature IDs by (device index, feature index) for events that go to the input engine.
type Routes = Arc<RwLock<HashMap<(u8, u8), u16>>>;

struct Worker {
    endpoint: PathBuf,
    link: Arc<Link>,
    receiver: bool,
    config: Arc<Config>,
    profile: String,
    slots: HashMap<u8, Slot>,
    /// Last time we tried to identify an unknown index, to avoid retry storms.
    tried: HashMap<u8, Instant>,
    /// Indices of devices that are not mice, which are left alone.
    others: HashSet<u8>,
    updates: UnboundedSender<Update>,
    tx: mpsc::Sender<Msg>,
    input: Option<mpsc::Sender<InputMsg>>,
    routes: Routes,
}

pub fn spawn(
    info: HidrawInfo,
    config: Arc<Config>,
    profile: String,
    updates: UnboundedSender<Update>,
    input: Option<mpsc::Sender<InputMsg>>,
) -> std::io::Result<Handle> {
    let transport = Hidraw::open(&info)?;
    let receiver = info.bus == BUS_USB && receiver::is_receiver(info.product);
    spawn_with(Box::new(transport), info.path, receiver, config, profile, updates, input)
}

/// Starts a worker on any transport. `receiver` says whether devices sit at
/// indices 1 to 6 behind it, or directly at index 0xFF.
pub fn spawn_with(
    transport: Box<dyn Transport>,
    endpoint: PathBuf,
    receiver: bool,
    config: Arc<Config>,
    profile: String,
    updates: UnboundedSender<Update>,
    input: Option<mpsc::Sender<InputMsg>>,
) -> std::io::Result<Handle> {
    let (tx, rx) = mpsc::channel();
    let sink = tx.clone();
    let routes: Routes = Arc::default();
    let (sink_routes, sink_input, sink_endpoint) = (routes.clone(), input.clone(), endpoint.clone());
    let link = Link::new(transport, DAEMON_SWIDS, move |i| {
        // Button events skip the worker's queue so settings work never delays them.
        if let (Incoming::Event(p), Some(input)) = (&i, &sink_input)
            && let Some(feature) = sink_routes.read().ok().and_then(|r| r.get(&(p.device, p.sub_id)).copied())
        {
            let _ = input.send(InputMsg::Event { endpoint: sink_endpoint.clone(), feature, packet: p.clone() });
            return;
        }
        let _ = sink.send(Msg::Link(i));
    })?
    .with_timeout(Duration::from_millis(1500));
    let worker_tx = tx.clone();
    let thread = thread::Builder::new().name(format!("hidpp {}", endpoint.display())).spawn(move || {
        let gone = (endpoint.clone(), updates.clone());
        let mut w = Worker {
            endpoint,
            link: Arc::new(link),
            receiver,
            config,
            profile,
            slots: HashMap::new(),
            tried: HashMap::new(),
            others: HashSet::new(),
            updates,
            tx: worker_tx,
            input,
            routes,
        };
        let crashed = catch_unwind(AssertUnwindSafe(|| w.run(rx))).is_err();
        // However the thread ended, nothing its devices held may stay down.
        for &index in w.slots.keys() {
            w.release_input(index);
        }
        if crashed {
            error!(endpoint = %gone.0.display(), "device thread crashed");
            let _ = gone.1.send(Update::Gone { endpoint: gone.0 });
        }
    })?;
    Ok(Handle { tx, thread: Some(thread) })
}

/// What is read from a device once, when it is first seen.
struct Identified {
    identity: Identity,
    /// Feature IDs by feature index, for the features whose events are handled.
    features: HashMap<u8, u16>,
    controls: Vec<reprog::Control>,
    counts: WheelCounts,
}

/// The features whose events the worker or the input engine act on.
const EVENT_FEATURES: [u16; 5] = [battery::ID, WIRELESS_STATUS, reprog::ID, hires_wheel::ID, thumb_wheel::ID];

/// A reading the device may not offer: `None` when it says it cannot give it.
fn optional<T>(read: Result<T, Error>) -> Result<Option<T>, Error> {
    match read {
        Ok(v) => Ok(Some(v)),
        Err(e) if e.is_refusal() => Ok(None),
        Err(e) => Err(e),
    }
}

/// Reads who a device is and what it has. A device that is not a mouse gives
/// back its kind and is not read any further. A reading that fails is an
/// error, so a device is never kept half known.
fn identify(dev: &mut Device) -> Result<Result<Identified, info::Kind>, Error> {
    if let Some(kind) = info::known_kind(dev)?
        && !kind.is_pointer()
    {
        return Ok(Err(kind));
    }
    let mut features = HashMap::new();
    for id in EVENT_FEATURES {
        if let Some(slot) = dev.feature(id)? {
            features.insert(slot.index, id);
        }
    }
    let name = optional(info::name(dev))?.unwrap_or_default();
    let mut models: Vec<String> = Vec::new();
    let mut unit_id = String::new();
    if let Some(ids) = optional(info::ids(dev))? {
        unit_id = ids.unit_id;
        for (_, m) in ids.transports {
            if !models.contains(&m) {
                models.push(m);
            }
        }
    }
    let controls = optional(reprog::controls(dev))?.unwrap_or_default();
    let mut counts = WheelCounts::default();
    if let Some(c) = optional(hires_wheel::capabilities(dev))? {
        counts.main = c.multiplier.max(1) as u16;
    }
    if let Some(t) = optional(thumb_wheel::info(dev))?
        && t.native_resolution > 0
    {
        counts.thumb = (t.diverted_resolution / t.native_resolution).max(1);
    }
    Ok(Ok(Identified { identity: Identity { unit_id, models, name }, features, controls, counts }))
}

/// Puts every control back to plain reporting, logging what was left
/// diverted. Returns whether it got through all of them.
fn undivert(index: u8, dev: &mut Device, controls: &[reprog::Control]) -> bool {
    match diversion::clear_known(dev, controls) {
        Ok(cleared) => {
            if !cleared.is_empty() {
                info!(index, "cleared diversion: {}", cleared.join(", "));
            }
            true
        }
        Err(e) => {
            warn!(index, "could not clear diversion: {e}");
            false
        }
    }
}

/// The DPI after `current` in `list`, or the first when `current` is not in it.
fn next_dpi(list: &[u16], current: u16) -> Option<u16> {
    let at = list.iter().position(|&v| v == current);
    list.get(at.map_or(0, |i| (i + 1) % list.len())).copied()
}

/// Asks the input engine to get its output ready. Returns why it cannot be
/// used, if it cannot.
fn check_output(input: &mpsc::Sender<InputMsg>) -> Option<String> {
    let (reply, answer) = mpsc::channel();
    if input.send(InputMsg::Prepare(reply)).is_err() {
        return Some("the input thread has stopped".into());
    }
    match answer.recv_timeout(Duration::from_secs(2)) {
        Ok(ready) => ready.err(),
        Err(_) => Some("the input thread did not answer".into()),
    }
}

/// A profile's buttons, wheels and gesture timing, with what it inherits merged in.
#[derive(Clone, Debug, PartialEq)]
struct Resolved {
    bindings: BTreeMap<String, Binding>,
    wheels: Wheels,
    timing: Timing,
}

impl Resolved {
    fn of(config: &Config, profile: &str) -> Self {
        Resolved {
            bindings: config.buttons(profile).unwrap_or_default(),
            wheels: config.wheels(profile).unwrap_or_default(),
            timing: config.timing(profile).unwrap_or_default(),
        }
    }
}

/// Diverts or remaps the bound buttons and tells the input engine what each
/// diverted one does. Returns what could not be done.
fn apply_buttons(
    slot: &mut Slot,
    want: &Resolved,
    endpoint: &std::path::Path,
    index: u8,
    input: Option<&mpsc::Sender<InputMsg>>,
    tx: &mpsc::Sender<Msg>,
) -> Vec<String> {
    slot.applied = Some(want.clone());
    let bindings = &want.bindings;
    let mut wheels = want.wheels.clone();
    let timing = want.timing;
    let idle = slot.plan.controls.is_empty() && slot.wheel_before.is_none() && !slot.thumb_diverted;
    if bindings.is_empty() && !wheels.scroll.smooth() && wheels.thumb.is_none() && idle {
        slot.unsettled = false;
        return Vec::new();
    }
    let mut plan = diversion::plan(bindings, &slot.controls);
    let mut errors = plan.errors.clone();
    // Bindings that load but can do nothing are said here, where clients look.
    for (name, binding) in bindings {
        errors.extend(binding.problems().into_iter().map(|why| format!("{name}: {why}")));
    }
    if let Some(why) = wheels.thumb.as_ref().and_then(|t| t.tap.as_ref()).and_then(|a| a.problem()) {
        errors.push(format!("thumb wheel tap: {why}"));
    }

    // A control or wheel taken over with nothing able to send its input would go dead.
    let binding = |cid: u16| reprog::control_name(cid).and_then(|n| bindings.get(n));
    let injects = |cid: u16, h: &Handling| {
        matches!(h, Handling::Divert { .. }) && binding(cid).is_some_and(Binding::needs_output)
    };
    let wants_output =
        wheels.scroll.smooth() || wheels.thumb.is_some() || plan.controls.iter().any(|(&cid, h)| injects(cid, h));
    if wants_output && let Some(why) = input.and_then(check_output) {
        // Not what was asked for, so the next switch tries again.
        slot.applied = None;
        plan.controls.retain(|&cid, h| {
            let skip = injects(cid, h);
            if skip {
                errors.push(format!(
                    "{}: cannot send its keys or clicks, {why}",
                    reprog::control_name(cid).unwrap_or("control")
                ));
            }
            !skip
        });
        if wheels.scroll.smooth() {
            errors.push(format!("smooth scrolling: cannot send scrolling, {why}"));
            wheels.scroll.smooth = Some(false);
        }
        if wheels.thumb.take().is_some() {
            errors.push(format!("thumb wheel: cannot send its actions, {why}"));
        }
    }

    let diverted: BTreeMap<u16, _> = plan
        .controls
        .iter()
        .filter(|(_, h)| matches!(h, Handling::Divert { .. }))
        .filter_map(|(cid, _)| {
            let name = reprog::control_name(*cid)?;
            bindings.get(name).map(|b| (*cid, b.clone()))
        })
        .collect();
    let (smooth, thumb) = (wheels.scroll.smooth(), wheels.thumb.is_some());
    // The engine learns the actions first, so a button that stays taken over
    // never does its old action while the device is being written to.
    if let Some(input) = input {
        let msg = InputMsg::Bindings {
            endpoint: endpoint.to_path_buf(),
            index,
            bindings: diverted,
            wheels,
            counts: slot.counts,
            timing,
            worker: Sender(tx.clone()),
        };
        let _ = input.send(msg);
    }
    let mut failed = diversion::apply(&mut slot.device, &plan, &slot.plan);
    failed.extend(apply_wheels(slot, smooth, thumb));
    slot.unsettled = failed.retry;
    slot.plan = plan;
    errors.extend(failed.errors);
    errors
}

/// Takes over or gives back the main wheel and the thumb wheel. Written every
/// time, since a device that lost power has forgotten.
fn apply_wheels(slot: &mut Slot, smooth: bool, thumb: bool) -> Failures {
    let mut failed = Failures::default();
    if smooth || slot.wheel_before.is_some() {
        let r = hires_wheel::mode(&mut slot.device).and_then(|m| {
            if smooth {
                slot.wheel_before.get_or_insert(hires_wheel::Mode { diverted: false, ..m });
                // Direction is a device setting and stays as it is now.
                hires_wheel::set_mode(&mut slot.device, hires_wheel::Mode { diverted: true, hires: true, ..m })
            } else {
                let before = slot.wheel_before.unwrap_or_default();
                hires_wheel::set_mode(&mut slot.device, hires_wheel::Mode { inverted: m.inverted, ..before })
            }
        });
        match r {
            // The mode to go back to is kept until the wheel has gone back to it.
            Ok(()) if !smooth => slot.wheel_before = None,
            Ok(()) => {}
            Err(e) => failed.push("smooth scrolling", &e),
        }
    }
    if thumb || slot.thumb_diverted {
        let r = thumb_wheel::status(&mut slot.device)
            .and_then(|t| thumb_wheel::set(&mut slot.device, thumb_wheel::Status { diverted: thumb, ..t }));
        match r {
            Ok(()) => slot.thumb_diverted = thumb,
            Err(e) => failed.push("thumb wheel", &e),
        }
    }
    failed
}

fn errors_to_strings(errors: Vec<(&'static str, Error)>) -> Vec<String> {
    errors.into_iter().map(|(n, e)| format!("{n}: {e}")).collect()
}

impl Worker {
    fn run(&mut self, rx: Receiver<Msg>) {
        info!(endpoint = %self.endpoint.display(), receiver = self.receiver, "endpoint opened");
        if self.receiver
            && let Err(e) = receiver::enable_notifications(self.link.as_ref())
        {
            warn!("could not enable receiver notifications: {e}");
        }
        let indices: Vec<u8> = if self.receiver { receiver::SLOTS.collect() } else { vec![DIRECT] };
        for index in indices {
            self.connect(index, None, None);
        }

        let mut next = None;
        while let Some(mut msg) = next.take().or_else(|| rx.recv().ok()) {
            // Only the last of several profile switches waiting in a row matters.
            while let Msg::Command(Command::Profile { done, .. }) = &mut msg {
                match rx.try_recv() {
                    Ok(later @ Msg::Command(Command::Profile { .. })) => {
                        if let Some(done) = done.take() {
                            let _ = done.send(Ok(()));
                        }
                        msg = later;
                    }
                    Ok(other) => {
                        next = Some(other);
                        break;
                    }
                    Err(_) => break,
                }
            }
            match msg {
                Msg::Command(Command::Shutdown) => {
                    for (index, slot) in self.slots.iter_mut().filter(|(_, s)| s.online && !s.ignored) {
                        // A shift still held would otherwise outlast the daemon.
                        if let Some(before) = slot.dpi_before_shift.take() {
                            let _ = dpi::set(&mut slot.device, 0, before);
                        }
                        // One lost reply must not leave buttons dead once nobody is listening.
                        let _ = undivert(*index, &mut slot.device, &slot.controls)
                            || undivert(*index, &mut slot.device, &slot.controls);
                    }
                    return;
                }
                Msg::Command(cmd) => self.command(cmd),
                Msg::Link(Incoming::Event(p)) => self.event(p),
                Msg::Link(Incoming::Closed(e)) => {
                    info!(endpoint = %self.endpoint.display(), "endpoint closed: {e}");
                    let _ = self.updates.send(Update::Gone { endpoint: self.endpoint.clone() });
                    return;
                }
                Msg::Retry { index, attempt, since } => self.connect(index, Some(attempt), since),
            }
        }
    }

    fn schedule_retry(&self, index: u8, attempt: u8, since: Option<Instant>) {
        let tx = self.tx.clone();
        thread::spawn(move || {
            thread::sleep(RETRY_DELAY);
            let _ = tx.send(Msg::Retry { index, attempt, since });
        });
    }

    /// Identifies a device if needed, applies its settings and reports it online,
    /// or only what changed when this is another notice of the same reconnect.
    /// `attempt` counts the tries so far when the device is expected to be there.
    /// A device that answers but cannot be read, or whose ping gets no reply, is
    /// tried again a few times without blocking this thread. `since` is when the
    /// device announced a reconnect, for measuring how quickly it was ready.
    fn connect(&mut self, index: u8, attempt: Option<u8>, since: Option<Instant>) {
        if self.others.contains(&index) || self.slots.get(&index).is_some_and(|s| s.ignored) {
            return;
        }
        // The device may have reset, so nothing it held is taken as still in place.
        if let Some(slot) = self.slots.get_mut(&index) {
            slot.applied = None;
            slot.wanted = None;
        }
        let mut dev = Device::new(self.link.clone() as Arc<dyn Exchange>, index);
        let major = match dev.ping() {
            Ok((major, _)) => major,
            Err(e) => {
                debug!(index, ?attempt, "ping failed: {e}");
                // An empty slot is refused by the receiver; silence is a reply that got lost.
                let lost = matches!(e, Error::Timeout);
                if let Some(n) = attempt.or(lost.then_some(0))
                    && n + 1 < RETRIES
                {
                    self.schedule_retry(index, n + 1, since);
                }
                return;
            }
        };
        if major < 2 {
            debug!(index, "ignoring HID++ 1.0 device");
            return;
        }

        let config = self.config.clone();
        let want = Resolved::of(&config, &self.profile);
        let slot = match self.slots.entry(index) {
            std::collections::hash_map::Entry::Occupied(e) => e.into_mut(),
            std::collections::hash_map::Entry::Vacant(e) => match identify(&mut dev) {
                Ok(Err(kind)) => {
                    info!(index, ?kind, "not a mouse; leaving it alone");
                    self.others.insert(index);
                    return;
                }
                Ok(Ok(Identified { identity, features, controls, counts })) => {
                    info!(index, name = %identity.name, unit = %identity.unit_id, "device found");
                    if let Ok(mut r) = self.routes.write() {
                        r.retain(|(i, _), _| *i != index);
                        for (&fi, &id) in &features {
                            if matches!(id, reprog::ID | hires_wheel::ID | thumb_wheel::ID) {
                                r.insert((index, fi), id);
                            }
                        }
                    }
                    e.insert(Slot {
                        device: dev,
                        cache: settings::Cache::default(),
                        undiverted: false,
                        identity,
                        features,
                        controls,
                        plan: Plan::default(),
                        applied: None,
                        button_errors: Vec::new(),
                        unsettled: false,
                        wanted: None,
                        counts,
                        wheel_before: None,
                        thumb_diverted: false,
                        dpi_before_shift: None,
                        online: false,
                        ignored: false,
                        settled: None,
                        reported: None,
                        battery_seen: false,
                    })
                }
                Err(err) => {
                    // It answered the ping, so it is there and worth asking again.
                    let n = attempt.unwrap_or(0);
                    warn!(index, attempt = n, "could not identify device: {err}");
                    if n + 1 < RETRIES {
                        self.schedule_retry(index, n + 1, since);
                    }
                    return;
                }
            },
        };
        // The receiver and the mouse both announce a reconnect. The second notice
        // is applied too, since the mouse may have reset, but is not a new reconnect.
        let repeat = slot.online && slot.settled.is_some_and(|at| at.elapsed() < REPEAT_WINDOW);
        // Leftovers from a crashed program go first, so they cannot undo our own diversion.
        if !slot.undiverted {
            slot.undiverted = undivert(index, &mut slot.device, &slot.controls);
        }
        // Buttons first: they are what the user notices after a wake.
        let button_errors = apply_buttons(slot, &want, &self.endpoint, index, self.input.as_ref(), &self.tx);
        slot.button_errors = button_errors;
        let mut errors = slot.button_errors.clone();
        let want = config.settings_for(&slot.identity);
        let applied = settings::apply_cached(&mut slot.device, &want, &mut slot.cache);
        slot.wanted = applied.errors.is_empty().then(|| want.clone());
        let latency = since.map(|t| t.elapsed());
        // A DPI shift cut short when the mouse went away ends here. The
        // config's own DPI, when it sets one and it took, is in place already.
        let dpi_in_place = want.dpi.is_some() && !applied.errors.iter().any(|(name, _)| *name == "dpi");
        if let Some(before) = slot.dpi_before_shift.take()
            && !dpi_in_place
            && let Err(e) = dpi::set(&mut slot.device, 0, before)
        {
            warn!(index, "could not put the DPI back after a shift: {e}");
        }
        errors.extend(errors_to_strings(applied.errors));
        if repeat {
            debug!(index, "another notice of the same reconnect");
            if !slot.battery_seen
                && let Ok(status) = battery::status(&mut slot.device)
            {
                slot.battery_seen = true;
                let _ = self.updates.send(Update::Battery { endpoint: self.endpoint.clone(), index, status });
            }
            let now = (settings::read(&mut slot.device), errors);
            slot.settled = Some(Instant::now());
            if slot.reported.as_ref() != Some(&now) {
                let (settings, errors) = now.clone();
                slot.reported = Some(now);
                let _ =
                    self.updates.send(Update::Settings { endpoint: self.endpoint.clone(), index, settings, errors });
            }
            return;
        }
        for e in &errors {
            warn!(index, "setting not applied: {e}");
        }
        if let Some(l) = latency {
            info!(index, ms = l.as_millis() as u64, "settings in place after reconnect");
        }
        slot.online = true;
        let _ = self.updates.send(Update::Online {
            endpoint: self.endpoint.clone(),
            index,
            identity: slot.identity.clone(),
            settings: applied.current,
            errors: errors.clone(),
            latency,
        });
        // Everything not needed to get the device right is read afterwards.
        slot.battery_seen = false;
        if let Ok(status) = battery::status(&mut slot.device) {
            slot.battery_seen = true;
            let _ = self.updates.send(Update::Battery { endpoint: self.endpoint.clone(), index, status });
        }
        let settings = settings::read(&mut slot.device);
        slot.settled = Some(Instant::now());
        slot.reported = Some((settings.clone(), errors.clone()));
        let _ = self.updates.send(Update::Settings { endpoint: self.endpoint.clone(), index, settings, errors });
    }

    fn offline(&mut self, index: u8) {
        if let Some(slot) = self.slots.get_mut(&index)
            && slot.online
        {
            slot.online = false;
            info!(index, "device went offline");
            self.release_input(index);
            let _ = self.updates.send(Update::Offline { endpoint: self.endpoint.clone(), index });
        }
    }

    /// Has the input engine let go of everything this device holds down.
    fn release_input(&self, index: u8) {
        if let Some(input) = &self.input {
            let _ = input.send(InputMsg::Offline { endpoint: self.endpoint.clone(), index });
        }
    }

    /// Reads the device's settings and publishes them, after a change made
    /// outside an apply.
    fn report_settings(&mut self, index: u8) {
        let Some(slot) = self.slots.get_mut(&index) else { return };
        let settings = settings::read(&mut slot.device);
        let errors = slot.button_errors.clone();
        slot.reported = Some((settings.clone(), errors.clone()));
        let _ = self.updates.send(Update::Settings { endpoint: self.endpoint.clone(), index, settings, errors });
    }

    fn event(&mut self, p: Packet) {
        if let Some(c) = receiver::parse_connection(&p) {
            debug!(?c, "connection notification");
            // A different device paired into the same slot must be identified afresh.
            let wpid = format!("{:04X}", c.wpid);
            if let Some(slot) = self.slots.get(&c.index)
                && !slot.identity.models.is_empty()
                && !slot.identity.models.contains(&wpid)
            {
                info!(index = c.index, %wpid, "a different device is now in this slot");
                self.offline(c.index);
                self.slots.remove(&c.index);
                self.forget_routes(c.index);
            }
            if c.linked {
                // Another device may have been paired into a slot that held no mouse.
                self.others.remove(&c.index);
                self.connect(c.index, Some(0), Some(Instant::now()));
            } else {
                self.offline(c.index);
            }
            return;
        }
        let index = p.device;
        let Some(slot) = self.slots.get(&index) else {
            // A device we have not met yet is talking; it probably just woke up.
            let recent = self.tried.get(&index).is_some_and(|t| t.elapsed() < Duration::from_secs(10));
            if p.sub_id < 0x80 && !recent {
                self.tried.insert(index, Instant::now());
                self.connect(index, Some(0), Some(Instant::now()));
            }
            return;
        };
        if slot.ignored {
            return;
        }
        let data = p.payload();
        match slot.features.get(&p.sub_id) {
            Some(&battery::ID) => {
                let status = battery::Status::parse(data);
                let _ = self.updates.send(Update::Battery { endpoint: self.endpoint.clone(), index, status });
            }
            Some(&WIRELESS_STATUS) if p.function() == 0 && data[0] == 1 => {
                debug!(index, "device reports reconnection");
                self.connect(index, Some(0), Some(Instant::now()));
            }
            // Any other event from a device thought to be away shows that it is back.
            _ if p.sub_id < 0x40 && !slot.online => self.connect(index, Some(0), Some(Instant::now())),
            _ => {}
        }
    }

    /// Stops sending this index's events straight to the input engine.
    fn forget_routes(&self, index: u8) {
        if let Ok(mut r) = self.routes.write() {
            r.retain(|(i, _), _| *i != index);
        }
    }

    fn device_action(&mut self, index: u8, action: &DeviceAction) -> Result<(), String> {
        self.with_slot(index, |s| match *action {
            DeviceAction::Haptic(w) => haptic::play(&mut s.device, w),
            DeviceAction::Dpi(v) => dpi::set(&mut s.device, 0, v),
            DeviceAction::DpiCycle(ref list) => {
                let current = dpi::get(&mut s.device, 0)?.current;
                match next_dpi(list, current) {
                    Some(v) => dpi::set(&mut s.device, 0, v),
                    None => Ok(()),
                }
            }
            DeviceAction::DpiShift(Some(v)) => {
                if s.dpi_before_shift.is_none() {
                    s.dpi_before_shift = Some(dpi::get(&mut s.device, 0)?.current);
                }
                dpi::set(&mut s.device, 0, v)
            }
            DeviceAction::DpiShift(None) => match s.dpi_before_shift.take() {
                Some(v) => dpi::set(&mut s.device, 0, v),
                None => Ok(()),
            },
            DeviceAction::SmartShiftToggle => {
                let mut st = smartshift::get(&mut s.device)?;
                st.mode = match st.mode {
                    smartshift::WheelMode::Ratchet => smartshift::WheelMode::FreeSpin,
                    smartshift::WheelMode::FreeSpin => smartshift::WheelMode::Ratchet,
                };
                smartshift::set(&mut s.device, st)
            }
            DeviceAction::Host(n) => hosts::switch_to(&mut s.device, n.saturating_sub(1)),
        })
    }

    fn with_slot<T>(&mut self, index: u8, f: impl FnOnce(&mut Slot) -> Result<T, Error>) -> Result<T, String> {
        let r = match self.slots.get_mut(&index) {
            Some(slot) if slot.online && !slot.ignored => f(slot),
            _ => return Err("device is asleep or disconnected".into()),
        };
        match r {
            Ok(v) => Ok(v),
            Err(e) => {
                let unreachable = matches!(&e, Error::Register(r) if r.is_unreachable());
                // One reply can get lost while the mouse is awake, so only a
                // device that also misses a ping is taken to be away.
                let silent =
                    matches!(&e, Error::Timeout) && self.slots.get(&index).is_some_and(|s| s.device.ping().is_err());
                if unreachable || silent {
                    self.offline(index);
                }
                Err(e.to_string())
            }
        }
    }

    /// Applies settings and reports the device's state. The report also lists
    /// bindings that are still not in place; the result only what failed here.
    fn apply_and_report(&mut self, index: u8, want: &DeviceSettings) -> Result<DeviceSettings, String> {
        let endpoint = self.endpoint.clone();
        let updates = self.updates.clone();
        let (current, errors, standing) = self.with_slot(index, |slot| {
            let started = Instant::now();
            let applied = settings::apply_cached(&mut slot.device, want, &mut slot.cache);
            debug!(index, ms = started.elapsed().as_millis() as u64, "settings applied");
            // A DPI set during a shift is the one to go back to when the shift ends.
            if let (Some(dpi), Some(before)) = (want.dpi, slot.dpi_before_shift.as_mut())
                && !applied.errors.iter().any(|(name, _)| *name == "dpi")
            {
                *before = dpi;
            }
            Ok((settings::read(&mut slot.device), errors_to_strings(applied.errors), slot.button_errors.clone()))
        })?;
        let reported: Vec<String> = standing.into_iter().chain(errors.iter().cloned()).collect();
        if let Some(slot) = self.slots.get_mut(&index) {
            slot.reported = Some((current.clone(), reported.clone()));
        }
        let _ = updates.send(Update::Settings { endpoint, index, settings: current.clone(), errors: reported });
        if errors.is_empty() { Ok(current) } else { Err(errors.join("; ")) }
    }

    fn command(&mut self, cmd: Command) {
        match cmd {
            Command::Configure { config, profile, force, done } => {
                self.config = config;
                self.profile = profile;
                let want = Resolved::of(&self.config, &self.profile);
                let online: Vec<u8> =
                    self.slots.iter().filter(|(_, s)| s.online && !s.ignored).map(|(i, _)| *i).collect();
                for index in online {
                    let (endpoint, input, tx) = (self.endpoint.clone(), self.input.clone(), self.tx.clone());
                    let Some(slot) = self.slots.get_mut(&index) else { continue };
                    // What the config asks of this device is in place already, unless
                    // it changed, a write went astray or all of it was asked for again.
                    if force || slot.unsettled || slot.applied.as_ref() != Some(&want) {
                        let errors = apply_buttons(slot, &want, &endpoint, index, input.as_ref(), &tx);
                        for e in &errors {
                            warn!(index, "setting not applied: {e}");
                        }
                        slot.button_errors = errors;
                    }
                    let settings = self.config.settings_for(&slot.identity);
                    if !force && slot.wanted.as_ref() == Some(&settings) {
                        let errors = slot.button_errors.clone();
                        if let Some((_, reported)) = &mut slot.reported {
                            reported.clone_from(&errors);
                        }
                        let _ = self.updates.send(Update::Unchanged { endpoint, index, errors });
                        continue;
                    }
                    let made_sure = self.apply_and_report(index, &settings).is_ok();
                    if let Some(slot) = self.slots.get_mut(&index) {
                        slot.wanted = made_sure.then_some(settings);
                    }
                }
                if let Some(done) = done {
                    let _ = done.send(Ok(()));
                }
            }
            Command::Profile { profile, done } => {
                self.profile = profile;
                let want = Resolved::of(&self.config, &self.profile);
                for (&index, slot) in self.slots.iter_mut().filter(|(_, s)| s.online && !s.ignored) {
                    // This is already in place.
                    if slot.applied.as_ref() == Some(&want) && !slot.unsettled {
                        continue;
                    }
                    let errors = apply_buttons(slot, &want, &self.endpoint, index, self.input.as_ref(), &self.tx);
                    for e in &errors {
                        warn!(index, "setting not applied: {e}");
                    }
                    slot.button_errors = errors.clone();
                    if let Some((_, reported)) = &mut slot.reported {
                        reported.clone_from(&errors);
                    }
                    let _ = self.updates.send(Update::ButtonErrors { endpoint: self.endpoint.clone(), index, errors });
                }
                if let Some(done) = done {
                    let _ = done.send(Ok(()));
                }
            }
            Command::Set { index, settings, reply } => {
                let set = self.apply_and_report(index, &settings);
                if let Some(slot) = self.slots.get_mut(&index) {
                    match (&set, slot.wanted.as_mut()) {
                        // A value set by hand that the config then asks for needs no second write.
                        (Ok(_), Some(wanted)) => wanted.merge_from(&settings),
                        // What reached the device is not known, so the next reload looks.
                        _ => slot.wanted = None,
                    }
                }
                let _ = reply.send(set);
            }
            Command::Reapply { index, reply } => {
                let want = match self.slots.get(&index) {
                    Some(s) => self.config.settings_for(&s.identity),
                    None => DeviceSettings::default(),
                };
                let applied = self.apply_and_report(index, &want);
                if let Some(slot) = self.slots.get_mut(&index) {
                    slot.wanted = applied.is_ok().then_some(want);
                }
                let _ = reply.send(applied);
            }
            Command::PlayHaptic { index, waveform, reply } => {
                let _ = reply.send(self.with_slot(index, |s| haptic::play(&mut s.device, waveform)));
            }
            Command::SwitchHost { index, host, reply } => {
                let r = self.with_slot(index, |s| {
                    let state = hosts::state(&mut s.device)?;
                    if host >= state.count {
                        return Err(Error::Invalid(format!("channel must be between 1 and {}", state.count)));
                    }
                    hosts::switch_to(&mut s.device, host)
                });
                let _ = reply.send(r);
            }
            Command::Hosts { index, reply } => {
                let r = self.with_slot(index, |s| {
                    let state = hosts::state(&mut s.device)?;
                    let list = hosts::hosts(&mut s.device)?;
                    Ok((state.current, list.into_iter().map(|h| (h.index, h.paired, h.name)).collect()))
                });
                let _ = reply.send(r);
            }
            Command::RenameHost { index, host, name, reply } => {
                let _ = reply.send(self.with_slot(index, |s| hosts::rename(&mut s.device, host, &name)));
            }
            Command::Ignore { index } => {
                if let Some(s) = self.slots.get_mut(&index) {
                    s.ignored = true;
                    s.online = false;
                }
                self.forget_routes(index);
                self.release_input(index);
            }
            Command::Resume { index } => {
                // Identified afresh, so its routes and diversion are set up again.
                if self.slots.get(&index).is_some_and(|s| s.ignored) {
                    self.slots.remove(&index);
                    info!(index, "taking up a device another endpoint managed");
                    self.connect(index, Some(0), Some(Instant::now()));
                }
            }
            Command::Device { index, action } => match self.device_action(index, &action) {
                Err(e) => warn!(index, ?action, "button action failed: {e}"),
                // These change a setting that clients show.
                Ok(())
                    if matches!(
                        action,
                        DeviceAction::Dpi(_) | DeviceAction::DpiCycle(_) | DeviceAction::SmartShiftToggle
                    ) =>
                {
                    self.report_settings(index)
                }
                Ok(()) => {}
            },
            Command::Shutdown => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicBool, Ordering};

    use super::*;
    use hidpp::sim::{DEFAULT_DPI, Sim};
    use tokio::sync::mpsc::{UnboundedReceiver, unbounded_channel};

    fn config(dpi: u16) -> Arc<Config> {
        Arc::new(toml::from_str(&format!("[device.\"1A2B3C4D\"]\ndpi = {dpi}\n")).unwrap())
    }

    async fn next(rx: &mut UnboundedReceiver<Update>) -> Update {
        tokio::time::timeout(Duration::from_secs(5), rx.recv()).await.expect("worker update").expect("open")
    }

    #[tokio::test]
    async fn reapplies_settings_after_reconnect() {
        let (sim, transport) = Sim::receiver(2);
        let (utx, mut urx) = unbounded_channel();
        let h = spawn_with(Box::new(transport), "/dev/sim".into(), true, config(1600), "default".into(), utx, None)
            .unwrap();

        match next(&mut urx).await {
            Update::Online { index, identity, settings, errors, latency, .. } => {
                assert_eq!(index, 2);
                assert_eq!(identity.unit_id, "1A2B3C4D");
                assert_eq!(identity.models, vec!["B042".to_string()]);
                assert_eq!(settings.dpi, Some(1600));
                assert!(errors.is_empty(), "{errors:?}");
                assert!(latency.is_none(), "startup is not a reconnect");
            }
            other => panic!("expected online, got {other:?}"),
        }
        match next(&mut urx).await {
            Update::Battery { status, .. } => assert_eq!(status.percent, Some(80)),
            other => panic!("expected battery, got {other:?}"),
        }
        assert!(matches!(next(&mut urx).await, Update::Settings { .. }));
        assert_eq!(sim.state().dpi, 1600);

        sim.disconnect();
        assert!(matches!(next(&mut urx).await, Update::Offline { index: 2, .. }));

        sim.reconnect();
        match next(&mut urx).await {
            Update::Online { settings, latency, .. } => {
                assert_eq!(settings.dpi, Some(1600));
                assert!(latency.is_some_and(|l| l < Duration::from_millis(100)), "{latency:?}");
            }
            other => panic!("expected online, got {other:?}"),
        }
        assert!(matches!(next(&mut urx).await, Update::Battery { .. }));
        assert!(matches!(next(&mut urx).await, Update::Settings { .. }));
        assert_eq!(sim.state().dpi, 1600);

        sim.battery_event(42);
        match next(&mut urx).await {
            Update::Battery { status, .. } => assert_eq!(status.percent, Some(42)),
            other => panic!("expected battery, got {other:?}"),
        }

        let (done, done_rx) = oneshot::channel();
        h.send(Command::Configure { config: config(800), profile: "default".into(), force: false, done: Some(done) });
        done_rx.await.unwrap().unwrap();
        assert_eq!(sim.state().dpi, 800);
        assert!(matches!(next(&mut urx).await, Update::Settings { .. }));

        tokio::task::spawn_blocking(move || h.stop()).await.unwrap();
    }

    #[tokio::test]
    async fn both_notices_of_a_reconnect_are_reported_once() {
        let (sim, transport) = Sim::receiver(2);
        let (utx, mut urx) = unbounded_channel();
        let h = spawn_with(Box::new(transport), "/dev/sim".into(), true, config(1600), "default".into(), utx, None)
            .unwrap();
        while !matches!(next(&mut urx).await, Update::Settings { .. }) {}
        sim.disconnect();
        assert!(matches!(next(&mut urx).await, Update::Offline { .. }));

        sim.reconnect();
        assert!(matches!(next(&mut urx).await, Update::Online { .. }));
        assert!(matches!(next(&mut urx).await, Update::Battery { .. }));
        assert!(matches!(next(&mut urx).await, Update::Settings { .. }));
        settled(&h).await;
        assert!(matches!(next(&mut urx).await, Update::Unchanged { .. }), "only the answer to the reload just now");
        assert!(urx.try_recv().is_err());
        tokio::task::spawn_blocking(move || h.stop()).await.unwrap();
    }

    #[tokio::test]
    async fn a_later_notice_puts_right_a_mouse_that_reset_in_between() {
        let config = Arc::new(
            toml::from_str("[device.\"*\"]\ndpi = 1600\n[profile.default.buttons]\nback = \"none\"\n").unwrap(),
        );
        let (sim, transport) = Sim::receiver(2);
        let (utx, mut urx) = unbounded_channel();
        let h = spawn_with(Box::new(transport), "/dev/sim".into(), true, config, "default".into(), utx, None).unwrap();
        while !matches!(next(&mut urx).await, Update::Settings { .. }) {}
        assert!(sim.diverted(0x0053));

        {
            let mut s = sim.state();
            s.dpi = DEFAULT_DPI;
            s.reporting.clear();
        }
        sim.announce();
        for _ in 0..200 {
            if sim.state().dpi == 1600 && sim.diverted(0x0053) {
                break;
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        assert_eq!(sim.state().dpi, 1600);
        assert!(sim.diverted(0x0053));
        tokio::time::sleep(Duration::from_millis(50)).await;
        assert!(urx.try_recv().is_err(), "what clients were told still holds");

        // Something the config does not set changed too, so clients are told.
        sim.state().wheel_mode = 0x04;
        sim.announce();
        match next(&mut urx).await {
            Update::Settings { settings, .. } => assert_eq!(settings.wheel_invert, Some(true)),
            other => panic!("expected settings, got {other:?}"),
        }
        assert!(urx.try_recv().is_err(), "and it is not a new reconnect");
        tokio::task::spawn_blocking(move || h.stop()).await.unwrap();
    }

    #[tokio::test]
    async fn commands_fail_cleanly_when_offline() {
        let (sim, transport) = Sim::receiver(3);
        let (utx, mut urx) = unbounded_channel();
        let h = spawn_with(
            Box::new(transport),
            "/dev/sim".into(),
            true,
            Arc::new(Config::default()),
            "default".into(),
            utx,
            None,
        )
        .unwrap();
        assert!(matches!(next(&mut urx).await, Update::Online { index: 3, .. }));
        assert!(matches!(next(&mut urx).await, Update::Battery { .. }));
        assert!(matches!(next(&mut urx).await, Update::Settings { .. }));
        sim.disconnect();
        assert!(matches!(next(&mut urx).await, Update::Offline { .. }));

        let (reply, rx) = oneshot::channel();
        h.send(Command::Set { index: 3, settings: DeviceSettings { dpi: Some(1200), ..Default::default() }, reply });
        assert!(rx.await.unwrap().unwrap_err().contains("asleep"));
        tokio::task::spawn_blocking(move || h.stop()).await.unwrap();
    }

    #[tokio::test]
    async fn ignored_devices_are_left_alone() {
        let (sim, transport) = Sim::receiver(2);
        let (utx, mut urx) = unbounded_channel();
        let h = spawn_with(Box::new(transport), "/dev/sim".into(), true, config(1600), "default".into(), utx, None)
            .unwrap();
        assert!(matches!(next(&mut urx).await, Update::Online { .. }));
        assert!(matches!(next(&mut urx).await, Update::Battery { .. }));
        assert!(matches!(next(&mut urx).await, Update::Settings { .. }));
        h.send(Command::Ignore { index: 2 });
        sim.disconnect();
        sim.reconnect();
        tokio::time::sleep(Duration::from_millis(300)).await;
        assert_eq!(sim.state().dpi, DEFAULT_DPI);
        assert!(urx.try_recv().is_err());
        tokio::task::spawn_blocking(move || h.stop()).await.unwrap();
    }

    #[tokio::test]
    async fn ignored_devices_are_taken_up_when_resumed() {
        let (sim, transport) = Sim::receiver(2);
        let (utx, mut urx) = unbounded_channel();
        let h = spawn_with(Box::new(transport), "/dev/sim".into(), true, config(1600), "default".into(), utx, None)
            .unwrap();
        assert!(matches!(next(&mut urx).await, Update::Online { .. }));
        assert!(matches!(next(&mut urx).await, Update::Battery { .. }));
        assert!(matches!(next(&mut urx).await, Update::Settings { .. }));
        h.send(Command::Ignore { index: 2 });
        sim.disconnect();
        sim.reconnect();
        tokio::time::sleep(Duration::from_millis(100)).await;
        assert_eq!(sim.state().dpi, DEFAULT_DPI);

        h.send(Command::Resume { index: 2 });
        assert!(matches!(next(&mut urx).await, Update::Online { index: 2, .. }));
        assert_eq!(sim.state().dpi, 1600);
        tokio::task::spawn_blocking(move || h.stop()).await.unwrap();
    }

    /// A worker on a simulated receiver whose only device says it is a keyboard
    /// and has one control diverted by another program.
    fn keyboard() -> (Sim, Handle, UnboundedReceiver<Update>) {
        let (sim, transport) = Sim::receiver(2);
        {
            let mut s = sim.state();
            s.kind = 0;
            s.reporting.insert(0x00C4, (reprog::reporting::DIVERTED, 0));
        }
        let (utx, urx) = unbounded_channel();
        let h = spawn_with(Box::new(transport), "/dev/sim".into(), true, config(1600), "default".into(), utx, None)
            .unwrap();
        (sim, h, urx)
    }

    /// Waits until the worker has dealt with everything sent to it so far.
    async fn settled(h: &Handle) {
        let (done, wait) = oneshot::channel();
        h.send(Command::Configure { config: config(1600), profile: "default".into(), force: false, done: Some(done) });
        wait.await.unwrap().unwrap();
    }

    #[tokio::test]
    async fn a_keyboard_on_the_receiver_is_left_alone() {
        let (sim, h, mut urx) = keyboard();
        settled(&h).await;
        assert!(urx.try_recv().is_err(), "it is not registered");
        assert_eq!(sim.state().dpi, DEFAULT_DPI, "no settings are applied to it");

        let asked = sim.state().requests;
        sim.battery_event(40);
        settled(&h).await;
        assert_eq!(sim.state().requests, asked, "what it sends is not answered");

        sim.disconnect();
        sim.reconnect();
        sim.state().reporting.insert(0x00C4, (reprog::reporting::DIVERTED, 0));
        settled(&h).await;
        assert!(urx.try_recv().is_err(), "still a keyboard after it wakes");

        tokio::task::spawn_blocking(move || h.stop()).await.unwrap();
        assert!(sim.diverted(0x00C4), "what another program diverted stays diverted");
    }

    #[tokio::test]
    async fn a_mouse_paired_where_a_keyboard_was_is_taken() {
        let (sim, h, mut urx) = keyboard();
        settled(&h).await;
        assert!(urx.try_recv().is_err());

        sim.state().kind = 3;
        sim.disconnect();
        sim.reconnect();
        assert!(matches!(next(&mut urx).await, Update::Online { index: 2, .. }));
        assert_eq!(sim.state().dpi, 1600);
        tokio::task::spawn_blocking(move || h.stop()).await.unwrap();
    }

    #[tokio::test]
    async fn binding_errors_stay_reported_after_later_changes() {
        // The simulated mouse has no gesture button.
        let config: Arc<Config> =
            Arc::new(toml::from_str("[profile.default.buttons]\ngesture = \"key:f24\"\n").unwrap());
        let (_sim, transport) = Sim::receiver(2);
        let (utx, mut urx) = unbounded_channel();
        let h = spawn_with(Box::new(transport), "/dev/sim".into(), true, config.clone(), "default".into(), utx, None)
            .unwrap();
        let about_gesture = |errors: &[String]| errors.iter().any(|e| e.starts_with("gesture:"));
        match next(&mut urx).await {
            Update::Online { errors, .. } => assert!(about_gesture(&errors), "{errors:?}"),
            other => panic!("expected online, got {other:?}"),
        }
        assert!(matches!(next(&mut urx).await, Update::Battery { .. }));
        assert!(matches!(next(&mut urx).await, Update::Settings { .. }));

        let (reply, rx) = oneshot::channel();
        h.send(Command::Set { index: 2, settings: DeviceSettings { dpi: Some(1200), ..Default::default() }, reply });
        rx.await.unwrap().expect("the setting itself is fine");
        match next(&mut urx).await {
            Update::Settings { errors, .. } => assert!(about_gesture(&errors), "{errors:?}"),
            other => panic!("expected settings, got {other:?}"),
        }

        let (done, done_rx) = oneshot::channel();
        h.send(Command::Configure { config, profile: "default".into(), force: false, done: Some(done) });
        done_rx.await.unwrap().unwrap();
        match next(&mut urx).await {
            Update::Settings { errors, .. } => assert!(about_gesture(&errors), "{errors:?}"),
            other => panic!("expected settings, got {other:?}"),
        }
        tokio::task::spawn_blocking(move || h.stop()).await.unwrap();
    }

    /// What a test can do to the cable between the daemon and the simulated mouse.
    #[derive(Clone, Default)]
    struct Cable {
        unplugged: Arc<AtomicBool>,
        /// Set to make the next write never arrive.
        lose: Arc<AtomicBool>,
        /// The feature index and function of a request to lose once.
        lose_request: Arc<std::sync::Mutex<Option<(u8, u8)>>>,
    }

    impl Cable {
        fn unplug(&self) {
            self.unplugged.store(true, Ordering::SeqCst);
        }

        fn lose_next_write(&self) {
            self.lose.store(true, Ordering::SeqCst);
        }

        /// Loses the next request to this function of the feature at this index.
        fn lose_request(&self, feature_index: u8, function: u8) {
            *self.lose_request.lock().unwrap() = Some((feature_index, function));
        }
    }

    struct Cabled<T>(T, Cable);

    struct CabledWriter(Box<dyn hidpp::Writer>, Cable);

    impl hidpp::Writer for CabledWriter {
        fn write(&mut self, report: &[u8]) -> std::io::Result<()> {
            let asked = (report[2], report[3] >> 4);
            let mut wanted = self.1.lose_request.lock().unwrap();
            if self.1.lose.swap(false, Ordering::SeqCst) || *wanted == Some(asked) {
                *wanted = None;
                return Ok(());
            }
            drop(wanted);
            self.0.write(report)
        }
    }

    impl<T: Transport> Transport for Cabled<T> {
        fn read(&mut self, buf: &mut [u8], timeout: Duration) -> std::io::Result<Option<usize>> {
            if self.1.unplugged.load(Ordering::SeqCst) {
                return Err(std::io::Error::other("unplugged"));
            }
            // Short reads, so being unplugged is noticed without a waker.
            self.0.read(buf, timeout.min(Duration::from_millis(20)))
        }

        fn supports(&self, kind: hidpp::ReportKind) -> bool {
            self.0.supports(kind)
        }

        fn writer(&self) -> std::io::Result<Box<dyn hidpp::Writer>> {
            Ok(Box::new(CabledWriter(self.0.writer()?, self.1.clone())))
        }

        fn waker(&self) -> Option<Arc<dyn hidpp::Wake>> {
            None
        }
    }

    #[tokio::test]
    async fn one_lost_reply_does_not_take_the_mouse_offline() {
        let (sim, transport) = Sim::receiver(2);
        let cable = Cable::default();
        let (utx, mut urx) = unbounded_channel();
        let h = spawn_with(
            Box::new(Cabled(transport, cable.clone())),
            "/dev/sim".into(),
            true,
            config(1600),
            "default".into(),
            utx,
            None,
        )
        .unwrap();
        let set = |dpi: u16| {
            let (reply, rx) = oneshot::channel();
            h.send(Command::Set { index: 2, settings: DeviceSettings { dpi: Some(dpi), ..Default::default() }, reply });
            rx
        };
        // An answered command shows the worker has finished looking at the other slots.
        set(1600).await.unwrap().unwrap();

        cable.lose_next_write();
        h.send(Command::Device { index: 2, action: DeviceAction::Dpi(3200) });
        set(1200).await.unwrap().expect("the mouse is still there");
        assert_eq!(sim.state().dpi, 1200);

        sim.disconnect();
        loop {
            match next(&mut urx).await {
                Update::Offline { index: 2, .. } => break,
                Update::Online { .. } | Update::Battery { .. } | Update::Settings { .. } => {}
                other => panic!("expected offline, got {other:?}"),
            }
        }
        tokio::task::spawn_blocking(move || h.stop()).await.unwrap();
    }

    /// Starts a worker that loses its first request to one function of the
    /// simulated mouse, and returns how the mouse was registered once online.
    async fn identity_after_losing(feature_index: u8, function: u8) -> Identity {
        let config: Arc<Config> = Arc::new(toml::from_str("[profile.default.buttons]\nback = \"none\"\n").unwrap());
        let (sim, transport) = Sim::receiver(2);
        let cable = Cable::default();
        cable.lose_request(feature_index, function);
        let (utx, mut urx) = unbounded_channel();
        let h = spawn_with(
            Box::new(Cabled(transport, cable.clone())),
            "/dev/sim".into(),
            true,
            config,
            "default".into(),
            utx,
            None,
        )
        .unwrap();
        let identity = loop {
            if let Update::Online { identity, errors, latency, .. } = next(&mut urx).await {
                assert!(errors.is_empty(), "{errors:?}");
                assert!(latency.is_none(), "trying again at startup is not a reconnect");
                break identity;
            }
        };
        assert!(cable.lose_request.lock().unwrap().is_none(), "the request was sent, and lost");
        assert!(sim.diverted(0x0053), "its buttons are known, so the binding is in place");
        tokio::task::spawn_blocking(move || h.stop()).await.unwrap();
        identity
    }

    // The simulated mouse has its firmware IDs at feature index 2, its
    // controls at 6 and its wheel at 7.
    #[tokio::test]
    async fn a_reply_lost_while_reading_who_it_is_does_not_leave_it_half_known() {
        let identity = identity_after_losing(2, 0).await;
        assert_eq!((identity.unit_id.as_str(), identity.name.as_str()), ("1A2B3C4D", "Sim Master"));
        assert_eq!(identity.models, ["B042"]);
    }

    #[tokio::test]
    async fn a_reply_lost_while_reading_its_buttons_does_not_leave_it_without_any() {
        assert_eq!(identity_after_losing(6, 1).await.unit_id, "1A2B3C4D");
    }

    #[tokio::test]
    async fn a_reply_lost_while_reading_its_wheel_is_asked_for_again() {
        assert_eq!(identity_after_losing(7, 0).await.unit_id, "1A2B3C4D");
    }

    #[test]
    fn dpi_cycle_goes_to_the_value_after_the_current_one() {
        assert_eq!(next_dpi(&[800, 1600, 3200], 1600), Some(3200));
        assert_eq!(next_dpi(&[800, 1600, 3200], 3200), Some(800));
        assert_eq!(next_dpi(&[800, 1600, 3200], 1000), Some(800));
        assert_eq!(next_dpi(&[], 1000), None);
    }

    mod buttons {
        use super::*;
        use crate::input::{self, InputMsg, key_code, testing::Recorder};

        struct Rig {
            sim: Sim,
            worker: Handle,
            input: input::Handle,
            keys: Recorder,
            /// Names from `profile:` actions, in the order they ran.
            profiles: Arc<std::sync::Mutex<Vec<String>>>,
            updates: UnboundedReceiver<Update>,
            cable: Cable,
        }

        async fn rig(config_text: &str) -> Rig {
            rig_with(config_text, Recorder::default()).await
        }

        async fn rig_with(config_text: &str, keys: Recorder) -> Rig {
            let config: Config = toml::from_str(config_text).unwrap();
            let (sim, transport) = Sim::receiver(2);
            let cable = Cable::default();
            let transport = Cabled(transport, cable.clone());
            let profiles: Arc<std::sync::Mutex<Vec<String>>> = Arc::default();
            let seen = profiles.clone();
            let input =
                input::spawn(Box::new(keys.clone()), Box::new(move |name| seen.lock().unwrap().push(name))).unwrap();
            let (utx, mut updates) = unbounded_channel();
            let worker = spawn_with(
                Box::new(transport),
                "/dev/sim".into(),
                true,
                Arc::new(config),
                "default".into(),
                utx,
                Some(input.sender()),
            )
            .unwrap();
            loop {
                if let Update::Settings { .. } = next(&mut updates).await {
                    break;
                }
            }
            Rig { sim, worker, input, keys, profiles, updates, cable }
        }

        impl Rig {
            /// Waits until the recorder has seen `n` key events.
            async fn keys(&self, n: usize) -> Vec<(u16, bool)> {
                for _ in 0..200 {
                    let got = self.keys.0.lock().unwrap().clone();
                    if got.len() >= n {
                        return got;
                    }
                    tokio::time::sleep(Duration::from_millis(5)).await;
                }
                self.keys.0.lock().unwrap().clone()
            }

            /// Loads a new config and reads the settings report it causes.
            async fn configure(&mut self, config_text: &str) {
                let config: Config = toml::from_str(config_text).unwrap();
                let (done, wait) = oneshot::channel();
                self.worker.send(Command::Configure {
                    config: Arc::new(config),
                    profile: "default".into(),
                    force: false,
                    done: Some(done),
                });
                wait.await.unwrap().unwrap();
                while !matches!(next(&mut self.updates).await, Update::Settings { .. } | Update::Unchanged { .. }) {}
            }

            /// Switches to another profile and waits until it is in place.
            async fn profile(&self, name: &str) {
                let (done, wait) = oneshot::channel();
                self.worker.send(Command::Profile { profile: name.into(), done: Some(done) });
                wait.await.unwrap().unwrap();
            }

            /// Waits until `profile:` actions have run `n` times.
            async fn profiles(&self, n: usize) -> Vec<String> {
                for _ in 0..200 {
                    let got = self.profiles.lock().unwrap().clone();
                    if got.len() >= n {
                        return got;
                    }
                    tokio::time::sleep(Duration::from_millis(5)).await;
                }
                self.profiles.lock().unwrap().clone()
            }

            /// The errors the worker reports for the mouse right now.
            async fn errors(&mut self) -> Vec<String> {
                let (reply, rx) = oneshot::channel();
                self.worker.send(Command::Reapply { index: 2, reply });
                rx.await.unwrap().unwrap();
                loop {
                    if let Update::Settings { errors, .. } = next(&mut self.updates).await {
                        return errors;
                    }
                }
            }

            /// Waits for the next published DPI.
            async fn dpi(&mut self) -> Option<u16> {
                loop {
                    if let Update::Settings { settings, .. } = next(&mut self.updates).await {
                        return settings.dpi;
                    }
                }
            }

            async fn stop(self) {
                let Rig { worker, input, .. } = self;
                tokio::task::spawn_blocking(move || {
                    worker.stop();
                    input.stop();
                })
                .await
                .unwrap();
            }
        }

        fn k(name: &str) -> u16 {
            key_code(name).unwrap()
        }

        const PROFILES: &str = "[profile.default.buttons]\nback = \"key:f24\"\n\
                                [profile.gimp.buttons]\nback = \"key:f23\"\n\
                                [profile.same]\ninherit = \"default\"\n";

        #[tokio::test]
        async fn switching_profile_changes_what_a_button_does() {
            let r = rig(PROFILES).await;
            let click = async |n: usize| {
                r.sim.press(0x0053);
                r.sim.release(0x0053);
                r.keys(n).await[n - 2..].to_vec()
            };
            assert_eq!(click(2).await, [(k("KEY_F24"), true), (k("KEY_F24"), false)]);
            r.profile("gimp").await;
            assert_eq!(click(4).await, [(k("KEY_F23"), true), (k("KEY_F23"), false)]);
            r.profile("default").await;
            assert_eq!(click(6).await, [(k("KEY_F24"), true), (k("KEY_F24"), false)]);
            r.stop().await;
        }

        #[tokio::test]
        async fn switching_to_an_identical_profile_keeps_held_keys() {
            let r = rig(PROFILES).await;
            r.sim.press(0x0053);
            assert_eq!(r.keys(1).await, [(k("KEY_F24"), true)]);
            r.profile("same").await;
            tokio::time::sleep(Duration::from_millis(50)).await;
            assert_eq!(r.keys.0.lock().unwrap().len(), 1, "still held");
            r.sim.release(0x0053);
            assert_eq!(&r.keys(2).await[1..], &[(k("KEY_F24"), false)]);

            r.sim.press(0x0053);
            assert_eq!(r.keys(3).await.len(), 3);
            r.profile("gimp").await;
            assert_eq!(&r.keys(4).await[3..], &[(k("KEY_F24"), false)], "a real switch lets go first");
            r.stop().await;
        }

        #[tokio::test]
        async fn a_switch_keeps_what_unchanged_buttons_hold() {
            let text = "[profile.default.buttons]\nback = \"key:shift\"\nforward = \"key:f23\"\n\
                        [profile.other]\ninherit = \"default\"\n[profile.other.buttons]\nforward = \"key:f24\"\n";
            let r = rig(text).await;
            r.sim.press(0x0053);
            assert_eq!(r.keys(1).await, [(k("KEY_LEFTSHIFT"), true)]);
            r.profile("other").await;
            r.sim.press(0x0056);
            assert_eq!(&r.keys(2).await[1..], &[(k("KEY_F24"), true)], "back stays held and is not pressed again");
            r.sim.release(0x0056);
            r.sim.release(0x0053);
            assert_eq!(&r.keys(4).await[2..], &[(k("KEY_F24"), false), (k("KEY_LEFTSHIFT"), false)]);
            r.stop().await;
        }

        #[tokio::test]
        async fn a_button_held_through_a_switch_does_not_fire_its_new_binding() {
            let text = "[profile.default.buttons]\nback = \"key:shift\"\nforward = \"key:f23\"\n\
                        [profile.swap.buttons]\nback = \"key:f22\"\nforward = \"key:f24\"\n";
            let r = rig(text).await;
            r.sim.press(0x0053);
            assert_eq!(r.keys(1).await, [(k("KEY_LEFTSHIFT"), true)]);
            r.profile("swap").await;
            assert_eq!(&r.keys(2).await[1..], &[(k("KEY_LEFTSHIFT"), false)], "its binding changed, so it lets go");
            r.sim.press(0x0056);
            assert_eq!(&r.keys(3).await[2..], &[(k("KEY_F24"), true)]);
            tokio::time::sleep(Duration::from_millis(50)).await;
            assert_eq!(r.keys.0.lock().unwrap().len(), 3, "back, still down from before, is not a new press");
            r.sim.release(0x0056);
            r.sim.release(0x0053);
            r.sim.press(0x0053);
            assert_eq!(&r.keys(5).await[3..], &[(k("KEY_F24"), false), (k("KEY_F22"), true)]);
            r.stop().await;
        }

        #[tokio::test]
        async fn profile_switches_waiting_in_a_row_apply_the_last_one() {
            let r = rig(PROFILES).await;
            let (first, first_rx) = oneshot::channel();
            let (last, last_rx) = oneshot::channel();
            r.worker.send(Command::Profile { profile: "gimp".into(), done: Some(first) });
            r.worker.send(Command::Profile { profile: "default".into(), done: Some(last) });
            first_rx.await.unwrap().unwrap();
            last_rx.await.unwrap().unwrap();
            r.sim.press(0x0053);
            assert_eq!(r.keys(1).await, [(k("KEY_F24"), true)]);
            r.stop().await;
        }

        #[tokio::test]
        async fn profile_switches_report_binding_errors() {
            let text = "[profile.default.buttons]\nback = \"key:f24\"\n[profile.gimp.buttons]\ngesture = \"key:f24\"\n";
            let mut r = rig(text).await;
            r.profile("gimp").await;
            loop {
                if let Update::ButtonErrors { errors, .. } = next(&mut r.updates).await {
                    assert!(errors.iter().any(|e| e.starts_with("gesture:")), "{errors:?}");
                    break;
                }
            }
            assert!(!r.sim.diverted(0x0053), "back is given back");
            r.profile("default").await;
            loop {
                if let Update::ButtonErrors { errors, .. } = next(&mut r.updates).await {
                    assert!(errors.is_empty(), "{errors:?}");
                    break;
                }
            }
            r.stop().await;
        }

        #[tokio::test]
        async fn profile_actions_reach_the_daemon_unless_locked() {
            let r = rig("[profile.default.buttons]\nback = \"profile:gimp\"\nforward = { tap = \"profile:auto\" }\n\
                         [profile.default.thumb-wheel]\ntap = \"profile:default\"\n[profile.gimp]\n")
            .await;
            r.sim.press(0x0053);
            r.sim.release(0x0053);
            assert_eq!(r.profiles(1).await, ["gimp"]);
            r.sim.press(0x0056);
            r.sim.release(0x0056);
            assert_eq!(r.profiles(2).await, ["gimp", "auto"]);
            r.sim.thumb_wheel(0, 0, true);
            r.sim.thumb_wheel(0, 0, false);
            assert_eq!(r.profiles(3).await, ["gimp", "auto", "default"]);

            r.input.sender().send(InputMsg::Locked(true)).unwrap();
            r.sim.press(0x0053);
            r.sim.release(0x0053);
            r.sim.thumb_wheel(0, 0, true);
            r.sim.thumb_wheel(0, 0, false);
            tokio::time::sleep(Duration::from_millis(100)).await;
            assert_eq!(r.profiles.lock().unwrap().len(), 3);
            assert!(r.keys.0.lock().unwrap().is_empty(), "nothing was injected");
            r.stop().await;
        }

        #[tokio::test]
        async fn a_reload_that_changes_nothing_for_the_mouse_asks_it_nothing() {
            let text = "[device.\"*\"]\ndpi = 1600\n[profile.default.buttons]\nback = \"key:f24\"\n\
                        [profile.default.scroll]\nsmooth = true\n";
            let mut r = rig(text).await;
            let asked = |r: &Rig| r.sim.state().requests;
            // Answered once the worker has finished looking at the receiver's other slots.
            r.configure(text).await;
            let before = asked(&r);
            r.configure(text).await;
            r.configure(&format!("{text}[notifications]\nbattery-low = 30\n")).await;
            assert_eq!(asked(&r), before);

            // Something else undid it all behind the daemon's back.
            let undo = |r: &Rig| {
                let mut s = r.sim.state();
                s.reporting.clear();
                s.wheel_mode = 0;
                s.dpi = DEFAULT_DPI;
            };
            undo(&r);
            r.configure(text).await;
            assert!(!r.sim.diverted(0x0053) && r.sim.state().dpi == DEFAULT_DPI, "such a reload does not look");
            let (done, wait) = oneshot::channel();
            let config = Arc::new(toml::from_str(text).unwrap());
            r.worker.send(Command::Configure { config, profile: "default".into(), force: true, done: Some(done) });
            wait.await.unwrap().unwrap();
            assert!(r.sim.diverted(0x0053), "asked to apply it all, it does");
            let (wheel, dpi) = {
                let s = r.sim.state();
                (s.wheel_mode & 0x03, s.dpi)
            };
            assert_eq!((wheel, dpi), (0x03, 1600));

            undo(&r);
            let slower = text.replace("1600", "800");
            r.configure(&slower).await;
            assert_eq!(r.sim.state().dpi, 800, "a setting that changed is written");
            assert!(!r.sim.diverted(0x0053), "the buttons, which did not, are left");
            undo(&r);
            r.configure(&slower.replace("f24", "f23")).await;
            assert!(r.sim.diverted(0x0053), "a button that changed is written");
            assert_eq!(r.sim.state().dpi, DEFAULT_DPI, "the settings, which did not, are left");
            r.stop().await;
        }

        #[tokio::test]
        async fn a_write_that_was_lost_is_made_again_at_the_next_chance() {
            let text = "[profile.default.scroll]\nsmooth = true\n[profile.more.buttons]\nback = \"key:f24\"\n";
            let mut r = rig(text).await;
            // The simulated mouse has its controls at feature index 6; function 3 sets one.
            r.cable.lose_request(6, 3);
            r.profile("more").await;
            assert!(!r.sim.diverted(0x0053), "the write that takes the button over was lost");
            loop {
                if let Update::ButtonErrors { errors, .. } = next(&mut r.updates).await {
                    assert!(errors.iter().any(|e| e.starts_with("back:")), "{errors:?}");
                    break;
                }
            }
            r.profile("more").await;
            assert!(r.sim.diverted(0x0053), "asked for the same profile again, the write is made");
            loop {
                if let Update::ButtonErrors { errors, .. } = next(&mut r.updates).await {
                    assert!(errors.is_empty(), "{errors:?}");
                    break;
                }
            }
            r.stop().await;
        }

        #[tokio::test]
        async fn held_shortcut_keeps_modifiers_down_and_presses_the_key_once() {
            let r = rig("[profile.default.buttons]\nback = \"key:alt+tab\"\n").await;
            assert!(r.sim.diverted(0x0053));
            assert!(r.sim.press(0x0053));
            let down = vec![(k("KEY_LEFTALT"), true), (k("KEY_TAB"), true), (k("KEY_TAB"), false)];
            assert_eq!(r.keys(3).await, down);
            r.sim.release(0x0053);
            assert_eq!(&r.keys(4).await[3..], &[(k("KEY_LEFTALT"), false)]);
            r.stop().await;
        }

        #[tokio::test]
        async fn output_is_made_ready_when_something_is_bound() {
            use std::sync::atomic::Ordering;
            let r = rig("[profile.default.buttons]\nback = \"key:f24\"\n").await;
            for _ in 0..200 {
                if r.keys.2.load(Ordering::SeqCst) > 0 {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
            assert!(r.keys.2.load(Ordering::SeqCst) > 0, "ready before any button is pressed");
            assert!(r.keys.0.lock().unwrap().is_empty());
            r.stop().await;

            let r = rig("[profile.default.buttons]\nback = \"mouse:middle\"\n").await;
            tokio::time::sleep(Duration::from_millis(50)).await;
            assert_eq!(r.keys.2.load(Ordering::SeqCst), 0, "a remap inside the mouse needs no output");
            r.stop().await;
        }

        #[tokio::test]
        async fn nothing_that_needs_keys_is_taken_over_while_they_cannot_be_sent() {
            use std::sync::atomic::Ordering;
            let text = "[profile.default.buttons]\nback = \"key:f24\"\nforward = \"mouse:middle\"\nhaptic = \"dpi:3200\"\n\
                        [profile.default.scroll]\nsmooth = true\n[profile.default.thumb-wheel]\nmode = \"volume\"\n";
            let keys = Recorder::default();
            keys.3.store(true, Ordering::SeqCst);
            let mut r = rig_with(text, keys).await;
            assert!(!r.sim.diverted(0x0053), "back keeps working as a plain button");
            assert_eq!(r.sim.state().reporting.get(&0x0056), Some(&(0, 0x0052)), "the remap inside the mouse applies");
            assert!(r.sim.diverted(0x01A0), "a binding that sends no keys is still taken");
            assert_eq!(r.sim.state().wheel_mode & 0x01, 0, "the wheel is left to the system");
            assert!(!r.sim.state().thumb.0, "the thumb wheel is left to the system");
            let errors = r.errors().await;
            let why = "cannot send its keys or clicks, /dev/uinput is not writable (permission denied)";
            assert!(errors.contains(&format!("back: {why}")), "{errors:?}");
            assert!(errors.iter().any(|e| e.starts_with("smooth scrolling: ")), "{errors:?}");
            assert!(errors.iter().any(|e| e.starts_with("thumb wheel: ")), "{errors:?}");
            assert_eq!(errors.len(), 3, "{errors:?}");

            assert!(r.sim.press(0x01A0));
            assert_eq!(r.dpi().await, Some(3200));

            r.keys.3.store(false, Ordering::SeqCst);
            r.configure(text).await;
            assert!(r.sim.diverted(0x0053));
            assert_eq!(r.sim.state().wheel_mode & 0x01, 0x01);
            assert!(r.sim.state().thumb.0);
            assert!(r.errors().await.is_empty());
            r.sim.press(0x0053);
            assert_eq!(r.keys(1).await, vec![(k("KEY_F24"), true)]);
            r.stop().await;
        }

        #[tokio::test]
        async fn gesture_timing_comes_from_the_config() {
            let mut r = rig("[profile.default.buttons]\nback = { hold = \"key:f24\" }\n\
                         [profile.default.timing]\nhold-ms = 2000\n")
            .await;
            r.sim.press(0x0053);
            tokio::time::sleep(Duration::from_millis(700)).await;
            assert!(r.keys.0.lock().unwrap().is_empty(), "not a hold yet");
            r.sim.release(0x0053);

            r.configure(
                "[profile.default.buttons]\nback = { hold = \"key:f24\" }\n[profile.default.timing]\nhold-ms = 150\n",
            )
            .await;
            r.sim.press(0x0053);
            assert_eq!(r.keys(1).await, vec![(k("KEY_F24"), true)]);
            r.stop().await;
        }

        #[tokio::test]
        async fn dpi_cycle_steps_on_from_the_current_dpi() {
            let text = "[profile.default.buttons]\nback = \"dpi-cycle:800,1000,1600\"\n";
            let mut r = rig(text).await;
            assert_eq!(r.sim.state().dpi, DEFAULT_DPI);
            r.sim.press(0x0053);
            r.sim.release(0x0053);
            assert_eq!(r.dpi().await, Some(1600));
            r.sim.press(0x0053);
            r.sim.release(0x0053);
            assert_eq!(r.dpi().await, Some(800));
            r.configure(text).await;
            r.sim.press(0x0053);
            assert_eq!(r.dpi().await, Some(1000), "a reload does not start the cycle again");
            r.stop().await;
        }

        #[tokio::test]
        async fn thumb_wheel_tap_cycles_the_dpi() {
            let mut r = rig("[profile.default.thumb-wheel]\ntap = \"dpi-cycle:800,1600\"\n").await;
            for want in [800, 1600, 800] {
                r.sim.thumb_wheel(0, 0, true);
                r.sim.thumb_wheel(0, 0, false);
                assert_eq!(r.dpi().await, Some(want));
            }
            r.stop().await;
        }

        #[tokio::test]
        async fn pressed_shortcut_lets_go_at_once() {
            let r = rig("[profile.default.buttons]\nback = \"press:alt+tab\"\n").await;
            assert!(r.sim.press(0x0053));
            let all =
                vec![(k("KEY_LEFTALT"), true), (k("KEY_TAB"), true), (k("KEY_TAB"), false), (k("KEY_LEFTALT"), false)];
            assert_eq!(r.keys(4).await, all);
            r.sim.release(0x0053);
            tokio::time::sleep(std::time::Duration::from_millis(50)).await;
            assert_eq!(r.keys(4).await.len(), 4, "releasing the button sends nothing more");
            r.stop().await;
        }

        #[tokio::test]
        async fn mouse_button_bindings_are_remapped_in_the_device() {
            let r = rig("[profile.default.buttons]\nback = \"mouse:middle\"\n").await;
            assert_eq!(r.sim.state().reporting.get(&0x0053), Some(&(0, 0x0052)));
            assert!(!r.sim.press(0x0053), "a remapped button is not diverted");
            r.stop().await;
        }

        #[tokio::test]
        async fn remap_is_undone_when_the_button_gets_an_action() {
            let r = rig("[profile.default.buttons]\nback = \"mouse:middle\"\n").await;
            let config: Config = toml::from_str("[profile.default.buttons]\nback = \"key:f24\"\n").unwrap();
            let (done, wait) = oneshot::channel();
            r.worker.send(Command::Configure {
                config: Arc::new(config),
                profile: "default".into(),
                force: false,
                done: Some(done),
            });
            wait.await.unwrap().unwrap();
            assert_eq!(r.sim.state().reporting.get(&0x0053), Some(&(reprog::reporting::DIVERTED, 0)));
            r.stop().await;
        }

        #[tokio::test]
        async fn gestures_on_the_thumb_panel() {
            let r = rig("[profile.default.buttons]\nhaptic = { tap = \"key:f24\", up = \"key:volumeup\" }\n").await;
            assert_eq!(r.sim.state().reporting.get(&0x01A0).map(|x| x.0), Some(0x0011));
            r.sim.press(0x01A0);
            r.sim.motion(-6125, -7389);
            for _ in 0..8 {
                r.sim.motion(0, -20);
            }
            r.sim.release(0x01A0);
            assert_eq!(r.keys(2).await, vec![(k("KEY_VOLUMEUP"), true), (k("KEY_VOLUMEUP"), false)]);
            r.sim.press(0x01A0);
            r.sim.motion(0, 0);
            r.sim.release(0x01A0);
            assert_eq!(&r.keys(4).await[2..], &[(k("KEY_F24"), true), (k("KEY_F24"), false)]);
            r.stop().await;
        }

        #[tokio::test]
        async fn diversion_comes_back_after_reconnect() {
            let mut r = rig("[profile.default.buttons]\nforward = \"key:f24\"\n").await;
            r.sim.disconnect();
            r.sim.reconnect();
            loop {
                if let Update::Online { .. } = next(&mut r.updates).await {
                    break;
                }
            }
            assert!(r.sim.diverted(0x0056));
            r.sim.press(0x0056);
            assert_eq!(r.keys(1).await, vec![(k("KEY_F24"), true)]);
            r.stop().await;
        }

        #[tokio::test]
        async fn held_keys_are_released_when_the_mouse_goes_away() {
            let r = rig("[profile.default.buttons]\nback = \"key:shift\"\n").await;
            r.sim.press(0x0053);
            assert_eq!(r.keys(1).await, vec![(k("KEY_LEFTSHIFT"), true)]);
            r.sim.disconnect();
            assert_eq!(&r.keys(2).await[1..], &[(k("KEY_LEFTSHIFT"), false)]);
            r.stop().await;
        }

        #[tokio::test]
        async fn held_keys_are_released_when_the_receiver_is_unplugged() {
            let mut r =
                rig("[profile.default.buttons]\nback = \"key:shift\"\nforward = { hold = \"key:f24\" }\n").await;
            r.sim.press(0x0053);
            assert_eq!(r.keys(1).await, vec![(k("KEY_LEFTSHIFT"), true)]);
            r.sim.press(0x0056);
            r.cable.unplug();
            while !matches!(next(&mut r.updates).await, Update::Gone { .. }) {}
            assert_eq!(&r.keys(2).await[1..], &[(k("KEY_LEFTSHIFT"), false)]);
            tokio::time::sleep(Duration::from_millis(700)).await;
            assert_eq!(r.keys.0.lock().unwrap().len(), 2, "a press cut short does not turn into a hold");
            r.stop().await;
        }

        #[tokio::test]
        async fn a_button_that_changes_the_dpi_reports_it() {
            let mut r = rig("[profile.default.buttons]\nback = \"dpi:3200\"\n").await;
            r.sim.press(0x0053);
            match next(&mut r.updates).await {
                Update::Settings { settings, .. } => assert_eq!(settings.dpi, Some(3200)),
                other => panic!("expected settings, got {other:?}"),
            }
            r.stop().await;
        }

        #[tokio::test]
        async fn nothing_is_injected_while_locked() {
            let r = rig("[profile.default.buttons]\nback = \"key:f24\"\n").await;
            r.input.sender().send(InputMsg::Locked(true)).unwrap();
            r.sim.press(0x0053);
            r.sim.release(0x0053);
            tokio::time::sleep(Duration::from_millis(100)).await;
            assert!(r.keys.0.lock().unwrap().is_empty());
            r.input.sender().send(InputMsg::Locked(false)).unwrap();
            r.sim.press(0x0053);
            assert_eq!(r.keys(1).await, vec![(k("KEY_F24"), true)]);
            r.stop().await;
        }

        impl Rig {
            /// Waits until the recorder has seen `n` scroll frames.
            async fn frames(&self, n: usize) -> Vec<Vec<(u16, i32)>> {
                for _ in 0..200 {
                    let got = self.keys.1.lock().unwrap().clone();
                    if got.len() >= n {
                        return got;
                    }
                    tokio::time::sleep(Duration::from_millis(5)).await;
                }
                self.keys.1.lock().unwrap().clone()
            }
        }

        const WHEEL: u16 = 0x08;
        const WHEEL_HI: u16 = 0x0b;
        const HWHEEL: u16 = 0x06;
        const HWHEEL_HI: u16 = 0x0c;

        #[tokio::test]
        async fn smooth_scrolling_sends_hi_res_and_whole_notches() {
            let r = rig("[profile.default.scroll]\nsmooth = true\n").await;
            assert_eq!(r.sim.state().wheel_mode & 0x03, 0x03, "diverted in hi-res mode");
            r.sim.wheel(15);
            assert_eq!(r.frames(1).await, vec![vec![(WHEEL_HI, 120), (WHEEL, 1)]]);
            r.sim.wheel(7);
            r.sim.wheel(8);
            let f = r.frames(3).await;
            assert_eq!(f[1], vec![(WHEEL_HI, 56)], "half a notch is hi-res only");
            assert_eq!(f[2], vec![(WHEEL_HI, 64), (WHEEL, 1)]);
            r.sim.wheel(-15);
            assert_eq!(r.frames(4).await[3], vec![(WHEEL_HI, -120), (WHEEL, -1)]);
            r.stop().await;
        }

        #[tokio::test]
        async fn scroll_speed_multiplies() {
            let r = rig("[profile.default.scroll]\nsmooth = true\nspeed = 2.0\n").await;
            r.sim.wheel(15);
            assert_eq!(r.frames(1).await, vec![vec![(WHEEL_HI, 240), (WHEEL, 2)]]);
            r.stop().await;
        }

        #[tokio::test]
        async fn a_binding_that_can_do_nothing_is_reported() {
            let mut r =
                rig("[profile.default.buttons]\nback = \"key:KEY_NOPE\"\nforward = { tap = \"dpi-shift:400\" }\n\
                             [profile.default.thumb-wheel]\ntap = \"dpi:0\"\n")
                .await;
            let errors = r.errors().await;
            assert!(errors.contains(&"back: unknown key KEY_NOPE".to_string()), "{errors:?}");
            assert!(errors.iter().any(|e| e.starts_with("forward: tap: dpi-shift")), "{errors:?}");
            assert!(errors.contains(&"thumb wheel tap: a DPI of 0 cannot be set".to_string()), "{errors:?}");
            r.stop().await;
        }

        #[tokio::test]
        async fn a_slow_turn_adds_up_to_the_speed_asked_for() {
            let r = rig("[profile.default.scroll]\nsmooth = true\nspeed = 0.3\n").await;
            // One notch, a count at a time. A count is 8 units, so 2.4 at this speed.
            for _ in 0..15 {
                r.sim.wheel(1);
            }
            let frames = r.frames(15).await;
            let sent: i32 = frames.iter().flatten().filter(|(axis, _)| *axis == WHEEL_HI).map(|(_, v)| v).sum();
            assert_eq!(sent, 36, "three tenths of a notch of 120");
            r.stop().await;
        }

        #[tokio::test]
        async fn a_key_that_will_not_go_down_leaves_nothing_held() {
            let keys = Recorder::default();
            *keys.4.lock().unwrap() = Some(k("KEY_LEFTSHIFT"));
            let text = "[profile.default.buttons]\nback = \"key:ctrl+shift+t\"\nforward = \"press:ctrl+shift+t\"\n";
            let r = rig_with(text, keys).await;
            let let_go = [(k("KEY_LEFTCTRL"), true), (k("KEY_LEFTSHIFT"), false), (k("KEY_LEFTCTRL"), false)];
            r.sim.press(0x0053);
            assert_eq!(r.keys(3).await, let_go, "held shortcut");
            r.sim.release(0x0053);
            r.sim.press(0x0056);
            assert_eq!(&r.keys(6).await[3..], &let_go, "shortcut pressed once");
            tokio::time::sleep(Duration::from_millis(50)).await;
            assert_eq!(r.keys.0.lock().unwrap().len(), 6);
            r.stop().await;
        }

        #[tokio::test]
        async fn thumb_wheel_volume_and_tap() {
            let r = rig("[profile.default.thumb-wheel]\nmode = \"volume\"\ntap = \"key:f24\"\n").await;
            assert!(r.sim.state().thumb.0, "thumb wheel diverted");
            r.sim.thumb_wheel(0, 0, true);
            r.sim.thumb_wheel(3, 1, true);
            r.sim.thumb_wheel(3, 2, true);
            r.sim.thumb_wheel(0, 3, false);
            assert_eq!(r.keys(2).await, vec![(k("KEY_VOLUMEUP"), true), (k("KEY_VOLUMEUP"), false)]);
            r.sim.thumb_wheel(0, 0, true);
            r.sim.thumb_wheel(0, 0, false);
            assert_eq!(&r.keys(4).await[2..], &[(k("KEY_F24"), true), (k("KEY_F24"), false)]);
            tokio::time::sleep(Duration::from_millis(50)).await;
            assert_eq!(r.keys.0.lock().unwrap().len(), 4, "turning the wheel was not a tap");
            r.stop().await;
        }

        #[tokio::test]
        async fn thumb_wheel_horizontal_scroll() {
            let r = rig("[profile.default.thumb-wheel]\nmode = \"hscroll\"\n").await;
            r.sim.thumb_wheel(3, 1, true);
            r.sim.thumb_wheel(3, 2, true);
            let f = r.frames(2).await;
            assert_eq!(f, vec![vec![(HWHEEL_HI, 60)], vec![(HWHEEL_HI, 60), (HWHEEL, 1)]]);
            r.stop().await;
        }

        #[tokio::test]
        async fn wheels_are_given_back_and_taken_again_after_reconnect() {
            let mut r = rig("[profile.default.scroll]\nsmooth = true\n").await;
            r.sim.disconnect();
            r.sim.reconnect();
            loop {
                if let Update::Online { .. } = next(&mut r.updates).await {
                    break;
                }
            }
            assert_eq!(r.sim.state().wheel_mode & 0x03, 0x03);

            let (done, rx) = oneshot::channel();
            r.worker.send(Command::Configure {
                config: Arc::new(Config::default()),
                profile: "default".into(),
                force: false,
                done: Some(done),
            });
            rx.await.unwrap().unwrap();
            assert_eq!(r.sim.state().wheel_mode & 0x03, 0, "back to plain low-res reporting");
            r.stop().await;
        }

        #[tokio::test]
        async fn taking_the_wheel_keeps_its_direction() {
            let text = "[device.\"*\"]\nwheel-invert = true\n[profile.default.scroll]\nsmooth = true\n";
            let r = rig(text).await;
            assert_eq!(r.sim.state().wheel_mode, 0x07, "diverted, hi-res and inverted");
            let before = r.sim.state().wheel_writes.len();

            let (done, rx) = oneshot::channel();
            r.worker.send(Command::Configure {
                config: Arc::new(toml::from_str(text).unwrap()),
                profile: "default".into(),
                force: true,
                done: Some(done),
            });
            rx.await.unwrap().unwrap();
            let writes = r.sim.state().wheel_writes[before..].to_vec();
            assert!(!writes.is_empty(), "the wheel is written again");
            assert!(writes.iter().all(|m| m & 0x04 != 0), "direction was dropped on the way: {writes:02x?}");
            r.stop().await;
        }

        #[tokio::test]
        async fn toggle_holds_until_pressed_again() {
            let r = rig("[profile.default.buttons]\nback = { toggle = \"mouse:left\" }\n").await;
            r.sim.press(0x0053);
            r.sim.release(0x0053);
            assert_eq!(r.keys(1).await, vec![(k("BTN_LEFT"), true)]);
            tokio::time::sleep(Duration::from_millis(50)).await;
            assert_eq!(r.keys.0.lock().unwrap().len(), 1, "still held after release");
            r.sim.press(0x0053);
            r.sim.release(0x0053);
            assert_eq!(&r.keys(2).await[1..], &[(k("BTN_LEFT"), false)]);
            r.stop().await;
        }

        /// Waits until the simulated mouse is at `want` DPI, and returns where it is.
        async fn dpi_reaches(r: &Rig, want: u16) -> u16 {
            for _ in 0..200 {
                if r.sim.state().dpi == want {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
            r.sim.state().dpi
        }

        /// Sets the DPI as `familiar set` would, without the config knowing.
        async fn set_dpi(r: &Rig, dpi: u16) {
            let (reply, set) = oneshot::channel();
            let settings = DeviceSettings { dpi: Some(dpi), ..Default::default() };
            r.worker.send(Command::Set { index: 2, settings, reply });
            set.await.unwrap().unwrap();
        }

        #[tokio::test]
        async fn a_dpi_shift_ends_when_the_mouse_goes_away_or_the_daemon_stops() {
            let mut r = rig("[profile.default.buttons]\nback = \"dpi-shift:400\"\n").await;
            set_dpi(&r, 1600).await;
            r.sim.press(0x0053);
            assert_eq!(dpi_reaches(&r, 400).await, 400);

            r.sim.disconnect();
            while !matches!(next(&mut r.updates).await, Update::Offline { .. }) {}
            // Answered after the release the engine sent when the mouse went away.
            let (done, wait) = oneshot::channel();
            let config = Arc::new(toml::from_str("[profile.default.buttons]\nback = \"dpi-shift:400\"\n").unwrap());
            r.worker.send(Command::Configure { config, profile: "default".into(), force: false, done: Some(done) });
            wait.await.unwrap().unwrap();
            r.sim.reconnect();
            while !matches!(next(&mut r.updates).await, Update::Online { .. }) {}
            assert_eq!(dpi_reaches(&r, 1600).await, 1600, "back at the DPI from before the shift");
            r.stop().await;

            let r = rig("[profile.default.buttons]\nback = \"dpi-shift:400\"\n").await;
            set_dpi(&r, 1600).await;
            r.sim.press(0x0053);
            assert_eq!(dpi_reaches(&r, 400).await, 400);
            let sim = r.sim.clone();
            r.stop().await;
            assert_eq!(sim.state().dpi, 1600, "a shift still held does not outlast the daemon");
        }

        #[tokio::test]
        async fn a_dpi_shift_goes_back_to_the_dpi_in_use_before_it() {
            let text = "[device.\"*\"]\ndpi = 1600\n[profile.default.buttons]\nback = \"dpi-shift:400\"\n";
            let mut r = rig(text).await;
            set_dpi(&r, 3200).await;
            r.sim.press(0x0053);
            assert_eq!(dpi_reaches(&r, 400).await, 400);
            r.sim.release(0x0053);
            assert_eq!(dpi_reaches(&r, 3200).await, 3200, "not the config's, which a later choice replaced");

            r.sim.press(0x0053);
            assert_eq!(dpi_reaches(&r, 400).await, 400);
            r.configure(&text.replace("1600", "800")).await;
            r.sim.release(0x0053);
            assert_eq!(dpi_reaches(&r, 800).await, 800, "a DPI set during the shift is the one it ends at");
            r.stop().await;
        }

        #[tokio::test]
        async fn dpi_shift_lasts_while_held() {
            let r = rig("[profile.default.buttons]\nback = \"dpi-shift:400\"\n").await;
            r.sim.press(0x0053);
            for _ in 0..200 {
                if r.sim.state().dpi == 400 {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
            assert_eq!(r.sim.state().dpi, 400);
            r.sim.release(0x0053);
            for _ in 0..200 {
                if r.sim.state().dpi == DEFAULT_DPI {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
            assert_eq!(r.sim.state().dpi, DEFAULT_DPI);
            r.stop().await;
        }

        impl Rig {
            /// Waits until the mouse has played `n` waveforms.
            async fn haptics(&self, n: usize) -> Vec<u8> {
                for _ in 0..200 {
                    let got = self.sim.state().haptics.clone();
                    if got.len() >= n {
                        return got;
                    }
                    tokio::time::sleep(Duration::from_millis(5)).await;
                }
                self.sim.state().haptics.clone()
            }
        }

        const KNOCK: u8 = 0x0C;

        #[tokio::test]
        async fn a_list_holds_its_keys_and_plays_its_haptic() {
            let r = rig("[profile.default.buttons]\nback = [\"key:shift\", \"mouse:left\", \"haptic:knock\"]\n").await;
            assert!(r.sim.diverted(0x0053), "a list with a mouse button is not remapped");
            r.sim.press(0x0053);
            assert_eq!(r.keys(2).await, vec![(k("KEY_LEFTSHIFT"), true), (k("BTN_LEFT"), true)]);
            assert_eq!(r.haptics(1).await, vec![KNOCK]);
            tokio::time::sleep(Duration::from_millis(50)).await;
            assert_eq!(r.keys.0.lock().unwrap().len(), 2, "held until the button is let go");
            r.sim.release(0x0053);
            assert_eq!(&r.keys(4).await[2..], &[(k("BTN_LEFT"), false), (k("KEY_LEFTSHIFT"), false)]);
            assert_eq!(r.sim.state().haptics.len(), 1, "letting go plays nothing");
            r.stop().await;
        }

        #[tokio::test]
        async fn a_hold_list_lasts_until_release() {
            let r = rig("[profile.default.buttons]\n\
                         haptic = { tap = \"key:f24\", hold = [\"key:super+tab\", \"haptic:knock\"] }\n\
                         [profile.default.timing]\nhold-ms = 150\n")
            .await;
            r.sim.press(0x01A0);
            let down = vec![(k("KEY_LEFTMETA"), true), (k("KEY_TAB"), true), (k("KEY_TAB"), false)];
            assert_eq!(r.keys(3).await, down);
            assert_eq!(r.haptics(1).await, vec![KNOCK]);
            tokio::time::sleep(Duration::from_millis(50)).await;
            assert_eq!(r.keys.0.lock().unwrap().len(), 3, "Super stays down");
            r.sim.release(0x01A0);
            assert_eq!(&r.keys(4).await[3..], &[(k("KEY_LEFTMETA"), false)]);
            r.stop().await;
        }

        #[tokio::test]
        async fn a_tap_list_runs_each_action_in_turn() {
            let r =
                rig("[profile.default.buttons]\nback = { tap = [\"key:f24\", \"key:f24\", \"haptic:knock\"] }\n").await;
            r.sim.press(0x0053);
            r.sim.release(0x0053);
            let f24 = k("KEY_F24");
            assert_eq!(r.keys(4).await, vec![(f24, true), (f24, false), (f24, true), (f24, false)]);
            assert_eq!(r.haptics(1).await, vec![KNOCK]);
            r.stop().await;
        }

        #[tokio::test]
        async fn a_thumb_wheel_tap_list_runs_each_action() {
            let r = rig("[profile.default.thumb-wheel]\ntap = [\"key:playpause\", \"haptic:damp-collision\"]\n").await;
            r.sim.thumb_wheel(0, 0, true);
            r.sim.thumb_wheel(0, 0, false);
            assert_eq!(r.keys(2).await, vec![(k("KEY_PLAYPAUSE"), true), (k("KEY_PLAYPAUSE"), false)]);
            assert_eq!(r.haptics(1).await, vec![0x03]);
            r.stop().await;
        }
    }
}
