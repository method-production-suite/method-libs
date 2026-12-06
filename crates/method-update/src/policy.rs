//! The suite's update behaviour (SUITE-STANDARDS.md, section 1), without
//! any UI framework, so an egui window and a Tauri window can share it:
//!
//! - the schedule: a first check 2 minutes after launch, then one every
//!   6 hours while the app runs ([`Schedule`]);
//! - the "Check for Updates Automatically" switch, on by default, kept in
//!   a small JSON file the app names, written atomically ([`Settings`]);
//! - whether What's New is due after an update ([`whats_new_due`]);
//! - the state machine a window draws: idle, checking, downloading, ready,
//!   installing, failed, and, where updates are not installed (Windows and
//!   Linux), available ([`Machine`], [`Updater::announcing`]). An automatic check that fails says
//!   nothing; a check the person asked for always answers;
//! - [`Updater`], which ties these to the network and the bundle swap, and
//!   refuses an offer lower than the highest one it ever accepted
//!   ([`crate::highwater`], kept beside the settings file).
//!
//! Nothing here starts a thread or a timer. The app's own timer (or a
//! thread of its own) asks [`Updater::due`] now and then and runs
//! [`Updater::check_now`] off the UI thread when it says so; the UI reads
//! [`Updater::status`].

use std::path::{Path, PathBuf};
use std::sync::{Mutex, MutexGuard};
use std::time::{Duration, Instant};

use semver::Version;
use serde::{Deserialize, Serialize};

use crate::config::AppConfig;
use crate::highwater::HighWater;
use crate::install::{Admin, InstallError, Installed, Writability, install_app};
use crate::target::Installer;
use crate::transport::{Update, check, download, newer_version};

/// The first automatic check, after the app starts.
pub const FIRST_CHECK: Duration = Duration::from_secs(2 * 60);
/// Then one every this long, while the app runs.
pub const CHECK_EVERY: Duration = Duration::from_secs(6 * 60 * 60);
/// How often an app's timer might ask [`Updater::due`]; any period well
/// under [`FIRST_CHECK`] will do.
pub const TICK: Duration = Duration::from_secs(30);

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

/// When the next automatic check is due.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Schedule {
    next: Instant,
    every: Duration,
}

impl Schedule {
    /// The suite's schedule for an app launched at `launched`.
    pub fn starting(launched: Instant) -> Self {
        Self::new(launched, FIRST_CHECK, CHECK_EVERY)
    }

    /// Any other schedule (tests, a rehearsal).
    pub fn new(launched: Instant, first: Duration, every: Duration) -> Self {
        Self {
            next: launched + first,
            every,
        }
    }

    /// True once a check is due at `now`; the next one is then `every`
    /// from now (a Mac that slept through several periods checks once).
    pub fn due(&mut self, now: Instant) -> bool {
        if now < self.next {
            return false;
        }
        self.next = now + self.every;
        true
    }

    pub fn next(&self) -> Instant {
        self.next
    }
}

/// The updater's settings, in the JSON file the app names.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Settings {
    /// Check now and then without being asked. On unless turned off.
    pub automatic: bool,
    /// The version whose What's New was shown last (or that ran first).
    pub seen: Option<String>,
}

impl Default for Settings {
    fn default() -> Self {
        Settings {
            automatic: true,
            seen: None,
        }
    }
}

impl Settings {
    /// Reads `file`; missing or unreadable means the defaults.
    pub fn load(file: &Path) -> Settings {
        Self::read(file).ok().flatten().unwrap_or_default()
    }

    /// Reads `file`: `Ok(None)` when there is none yet, `Err` when it is
    /// there but can't be read or parsed. Such a file may hold a "no" this
    /// build can't see, so [`Updater`] never writes over it on its own.
    pub fn read(file: &Path) -> Result<Option<Settings>, String> {
        let text = match std::fs::read_to_string(file) {
            Ok(t) => t,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(e) => return Err(format!("{}: {e}", file.display())),
        };
        serde_json::from_str(&text)
            .map(Some)
            .map_err(|e| format!("{}: {e}", file.display()))
    }

    /// Writes `file` atomically, making its folder if needed.
    pub fn save(&self, file: &Path) -> std::io::Result<()> {
        let bytes = serde_json::to_vec_pretty(self).map_err(std::io::Error::other)?;
        crate::fsutil::write_atomically(file, &bytes)
    }
}

/// Whether What's New is due for `current`, given the version last `seen`:
/// (show it, the version to remember now). A first run shows nothing (it
/// isn't an update); a newer version shows it (and is remembered once
/// shown); going back to an older one shows nothing.
pub fn whats_new_due(seen: Option<&str>, current: &str) -> (bool, Option<String>) {
    let Ok(now) = crate::manifest::parse_version(current) else {
        return (false, None);
    };
    match seen.map(crate::manifest::parse_version) {
        None | Some(Err(_)) => (false, Some(current.to_string())),
        Some(Ok(before)) if before < now => (true, None),
        Some(Ok(before)) if before == now => (false, None),
        Some(Ok(_)) => (false, Some(current.to_string())),
    }
}

/// Where an update is.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Phase {
    Idle,
    /// `manual`: the person asked (Help > Check for Updates), so the window
    /// says what is happening and how it ended.
    Checking {
        manual: bool,
    },
    Downloading {
        version: String,
        manual: bool,
    },
    /// Downloaded and its signature checked: "Restart to update" installs it.
    Ready {
        version: String,
    },
    Installing {
        version: String,
    },
    /// The app runs from a read-only place (translocated, or opened from
    /// its disk image): nothing is fetched until it is moved. The window
    /// can say [`crate::Messages::read_only`].
    ReadOnly,
    /// A newer version is out, and this copy only says so
    /// ([`Updater::announcing`]): the window shows it quietly, with a link
    /// to [`Updater::download_page`].
    Available {
        version: String,
    },
    /// A check (or its download) the person asked for didn't work. An
    /// automatic one never comes here: it goes back to idle, silently.
    Failed {
        message: String,
    },
}

/// A one-time answer the window shows in its quiet place, then lets go.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum Said {
    /// A check the person asked for found nothing newer.
    Current,
    /// A check (or its download) the person asked for didn't work.
    Failed,
    /// Restart to update couldn't install; the update is still ready.
    InstallFailed,
    /// A check the person asked for found the app in a read-only place.
    ReadOnly,
}

/// What a check asks for next.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Start {
    /// Go ahead and check.
    Check,
    /// A check or download is already under way (now counted as asked for,
    /// if this one was).
    Busy,
    /// An update is ready or installing already.
    Ready,
}

/// The state machine of an update. Every change goes through here.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Machine {
    pub phase: Phase,
}

impl Default for Machine {
    fn default() -> Self {
        Machine { phase: Phase::Idle }
    }
}

impl Machine {
    pub fn start_check(&mut self, manual: bool) -> Start {
        match &mut self.phase {
            Phase::Idle | Phase::Failed { .. } | Phase::ReadOnly | Phase::Available { .. } => {
                self.phase = Phase::Checking { manual };
                Start::Check
            }
            Phase::Checking { manual: m } | Phase::Downloading { manual: m, .. } => {
                *m |= manual;
                Start::Busy
            }
            Phase::Ready { .. } | Phase::Installing { .. } => Start::Ready,
        }
    }

    /// The check finished: `Ok(Some(v))` found version `v`, `Ok(None)` found
    /// nothing newer, `Err` didn't work. True when `v` should be
    /// downloaded; and what to tell a person who asked.
    pub fn checked(&mut self, found: Result<Option<String>, String>) -> (bool, Option<Said>) {
        let Phase::Checking { manual } = self.phase else {
            return (false, None);
        };
        match found {
            Ok(Some(version)) => {
                self.phase = Phase::Downloading { version, manual };
                (true, None)
            }
            Ok(None) => {
                self.phase = Phase::Idle;
                (false, manual.then_some(Said::Current))
            }
            Err(message) => (false, self.fail(manual, message)),
        }
    }

    /// The download finished: `Ok` downloaded and its signature checked.
    pub fn downloaded(&mut self, result: Result<(), String>) -> Option<Said> {
        let Phase::Downloading { version, manual } = &self.phase else {
            return None;
        };
        let manual = *manual;
        match result {
            Ok(()) => {
                self.phase = Phase::Ready {
                    version: version.clone(),
                };
                None
            }
            Err(message) => self.fail(manual, message),
        }
    }

    /// A failure: reported when the person asked, silent otherwise.
    fn fail(&mut self, manual: bool, message: String) -> Option<Said> {
        if manual {
            self.phase = Phase::Failed { message };
            Some(Said::Failed)
        } else {
            self.phase = Phase::Idle;
            None
        }
    }

    /// A check by a copy that only says what is out finished.
    fn announced(&mut self, found: Result<Option<String>, String>) -> Option<Said> {
        let Phase::Checking { manual } = self.phase else {
            return None;
        };
        match found {
            Ok(Some(version)) => {
                self.phase = Phase::Available { version };
                None
            }
            Ok(None) => {
                self.phase = Phase::Idle;
                manual.then_some(Said::Current)
            }
            Err(message) => self.fail(manual, message),
        }
    }

    /// The probe before the check found a read-only place: nothing is
    /// fetched. Said to a person who asked; shown as a phase either way.
    pub fn read_only(&mut self) -> Option<Said> {
        let Phase::Checking { manual } = self.phase else {
            return None;
        };
        self.phase = Phase::ReadOnly;
        manual.then_some(Said::ReadOnly)
    }

    /// The person has seen a failure: back to idle.
    pub fn dismiss(&mut self) {
        if matches!(self.phase, Phase::Failed { .. }) {
            self.phase = Phase::Idle;
        }
    }

    /// Restart to update was chosen: the version to install, if one is
    /// ready.
    pub fn start_install(&mut self) -> Option<String> {
        let Phase::Ready { version } = &self.phase else {
            return None;
        };
        let v = version.clone();
        self.phase = Phase::Installing { version: v.clone() };
        Some(v)
    }

    /// Installing failed: the update stays ready for another try.
    pub fn install_failed(&mut self) -> Said {
        if let Phase::Installing { version } = &self.phase {
            self.phase = Phase::Ready {
                version: version.clone(),
            };
        }
        Said::InstallFailed
    }

    pub fn is_ready(&self) -> bool {
        matches!(self.phase, Phase::Ready { .. })
    }

    /// What the window is told.
    pub fn status(&self, automatic: bool, available: bool, said: Option<Said>) -> Status {
        let (phase, version, manual, message) = match &self.phase {
            Phase::Idle => ("idle", None, false, None),
            Phase::Checking { manual } => ("checking", None, *manual, None),
            Phase::Downloading { version, manual } => {
                ("downloading", Some(version.clone()), *manual, None)
            }
            Phase::Ready { version } => ("ready", Some(version.clone()), false, None),
            Phase::Installing { version } => ("installing", Some(version.clone()), false, None),
            Phase::Failed { message } => ("failed", None, true, Some(message.clone())),
            Phase::ReadOnly => ("read-only", None, false, None),
            Phase::Available { version } => ("available", Some(version.clone()), false, None),
        };
        Status {
            phase,
            version,
            manual,
            message,
            said,
            automatic,
            available,
        }
    }
}

/// What the window is told; serializable, so a Tauri app can emit it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct Status {
    /// "idle", "checking", "downloading", "ready", "installing", "failed",
    /// "read-only" or "available".
    pub phase: &'static str,
    /// The update's version, once one was found.
    pub version: Option<String>,
    /// The person asked for this check: show its progress.
    pub manual: bool,
    /// Why a check the person asked for failed, or, when read-only, what to
    /// do about it.
    pub message: Option<String>,
    /// A one-time answer to show (then let go).
    pub said: Option<Said>,
    /// Automatic checks are on.
    pub automatic: bool,
    /// This build can update itself at all.
    pub available: bool,
}

/// The update policy for one running app: its settings, its schedule, its
/// state machine and the update it downloaded. Shareable across threads
/// (put it in an `Arc`); every method takes `&self`.
pub struct Updater {
    app: AppConfig,
    current: String,
    version: Option<Version>,
    unavailable: Option<String>,
    settings_file: Option<PathBuf>,
    settings: Mutex<Settings>,
    /// False while the settings file is one this build couldn't read: then
    /// nothing is written over it except the person's own choice.
    may_write: Mutex<bool>,
    /// Whether settings were read from the file (false: first run, no
    /// file, or one this build couldn't read).
    stored: bool,
    machine: Mutex<Machine>,
    pending: Mutex<Option<(Update, Vec<u8>)>>,
    schedule: Mutex<Schedule>,
    whats_new: Mutex<bool>,
    /// Asked before every check: can an update go where the app is?
    location: Option<LocationProbe>,
    /// The highest version a check offered and its download verified.
    high_water: Mutex<HighWater>,
    /// This copy only says what is out, and links here.
    page: Option<&'static str>,
    /// The version last found out, which a later failed check doesn't hide.
    out: Mutex<Option<String>>,
}

type LocationProbe = Box<dyn Fn() -> Writability + Send + Sync>;

impl Updater {
    /// The updater for `app`, running version `current`, launched at
    /// `launched`, keeping its settings in `settings_file` (`None`: kept in
    /// memory only). Reads the settings, and decides once whether What's New
    /// is due. Writes nothing: the settings are saved when a check
    /// completes, What's New is shown, or the person flips the switch, so an
    /// app can first supply its own starting value
    /// ([`Self::with_initial_automatic`]). A build that cannot update itself
    /// ([`AppConfig::unavailable_reason`], or a version that is not semver)
    /// never checks: no timer, no network.
    pub fn new(
        app: AppConfig,
        current: &str,
        settings_file: Option<PathBuf>,
        launched: Instant,
    ) -> Self {
        let read = settings_file.as_deref().map(Settings::read);
        let may_write = !matches!(read, Some(Err(_)));
        let stored = matches!(read, Some(Ok(Some(_))));
        let mut settings = read.and_then(|r| r.ok().flatten()).unwrap_or_default();
        let (due, remember) = whats_new_due(settings.seen.as_deref(), current);
        if let Some(v) = remember {
            settings.seen = Some(v);
        }
        let version = crate::manifest::parse_version(current).ok();
        let unavailable = app.unavailable_reason().or_else(|| {
            version
                .is_none()
                .then(|| format!("the running version {current:?} is not semver"))
        });
        Self {
            app,
            current: current.to_string(),
            version,
            unavailable,
            settings_file: settings_file.clone(),
            settings: Mutex::new(settings),
            may_write: Mutex::new(may_write),
            stored,
            machine: Mutex::new(Machine::default()),
            pending: Mutex::new(None),
            schedule: Mutex::new(Schedule::starting(launched)),
            whats_new: Mutex::new(due),
            location: None,
            high_water: Mutex::new(
                settings_file
                    .as_deref()
                    .map(|f| HighWater::at(HighWater::beside(f)))
                    .unwrap_or_default(),
            ),
            page: None,
            out: Mutex::new(None),
        }
    }

    /// On Windows and Linux, where this crate installs nothing: the copy
    /// says when a newer version is out (the "available" phase), on the same
    /// schedule and switch, and the window links to `page`, the app's own
    /// download page, built in. Nothing is downloaded or run
    /// ([`crate::transport::newer_version`]). On a Mac this changes nothing,
    /// and a page that isn't https is ignored.
    pub fn announcing(self, page: &'static str) -> Self {
        if crate::target::TargetSet::current(None).is_ok() {
            return self;
        }
        self.announcing_anywhere(page)
    }

    fn announcing_anywhere(mut self, page: &'static str) -> Self {
        self.page = page.starts_with("https://").then_some(page);
        self
    }

    /// Where "available" links: the app's own page, never anything read
    /// from the network. `None` on a copy that installs its own updates.
    pub fn download_page(&self) -> Option<&'static str> {
        self.page
    }

    /// The automatic-checks switch to start from when nothing is stored
    /// yet: an app migrating an older choice (a person who said no to a
    /// previous version's prompt keeps checks off) supplies it here. A value
    /// already in the settings file wins. Saved with the rest, later.
    pub fn with_initial_automatic(self, on: bool) -> Self {
        if !self.stored {
            lock(&self.settings).automatic = on;
        }
        self
    }

    /// The bundle the app runs from: before every check, a cheap probe
    /// ([`crate::install::install_location`]) makes sure an update could go
    /// there, and a read-only place (a translocated app, or one run from its
    /// disk image) is said instead of downloading an update that can't be
    /// installed.
    pub fn with_bundle(self, bundle: PathBuf) -> Self {
        self.with_location_probe(move || crate::install::install_location(&bundle))
    }

    /// The same with any probe (tests).
    pub fn with_location_probe(
        mut self,
        probe: impl Fn() -> Writability + Send + Sync + 'static,
    ) -> Self {
        self.location = Some(Box::new(probe));
        self
    }

    /// The same, on another schedule (tests, a rehearsal).
    pub fn with_schedule(self, schedule: Schedule) -> Self {
        *lock(&self.schedule) = schedule;
        self
    }

    pub fn app(&self) -> &AppConfig {
        &self.app
    }

    /// Why this build can't update itself, or `None` when it can.
    pub fn unavailable(&self) -> Option<&str> {
        self.unavailable.as_deref()
    }

    /// Whether automatic checks are on.
    pub fn automatic(&self) -> bool {
        lock(&self.settings).automatic
    }

    /// Turns automatic checks on or off, and keeps the choice: the
    /// person's own choice is written even over a file this build couldn't
    /// read, since it is what they want now.
    pub fn set_automatic(&self, on: bool) -> std::io::Result<()> {
        let mut s = lock(&self.settings);
        s.automatic = on;
        match &self.settings_file {
            Some(f) => {
                s.save(f)?;
                *lock(&self.may_write) = true;
                Ok(())
            }
            None => Ok(()),
        }
    }

    /// Writes the settings, unless the file is one this build couldn't read.
    fn persist(&self, s: &Settings) {
        if let (Some(f), true) = (&self.settings_file, *lock(&self.may_write)) {
            let _ = s.save(f);
        }
    }

    pub fn settings(&self) -> Settings {
        lock(&self.settings).clone()
    }

    pub fn phase(&self) -> Phase {
        lock(&self.machine).phase.clone()
    }

    /// What the window is told, with a one-time answer if there is one.
    pub fn status(&self, said: Option<Said>) -> Status {
        let mut status =
            lock(&self.machine).status(self.automatic(), self.unavailable.is_none(), said);
        if status.phase == "read-only" {
            status.message = Some(self.app.messages.read_only.clone());
        }
        // A quiet look doesn't hide what the last one found.
        if status.phase == "checking"
            && !status.manual
            && let Some(version) = lock(&self.out).clone()
        {
            status.phase = "available";
            status.version = Some(version);
        }
        status
    }

    /// The app's timer asks this now and then: true when an automatic check
    /// should run now (then run [`Self::check_now`] off the UI thread).
    pub fn due(&self, now: Instant) -> bool {
        let due = lock(&self.schedule).due(now);
        due && self.unavailable.is_none() && self.automatic()
    }

    /// One check, then the download if it found something. Blocks: run it
    /// on a thread of its own. `manual`: the person asked. Returns the
    /// one-time answer to show, if any.
    pub fn check_now(&self, manual: bool) -> Option<Said> {
        let config = self.app.transport(Some(Installer::App));
        let current = self.version.clone();
        if self.page.is_some() {
            return self.announce_with(manual, || match &current {
                Some(v) => newer_version(&config, v)
                    .map(|found| found.map(|v| v.to_string()))
                    .map_err(|e| e.to_string()),
                None => Err("the running version is not semver".into()),
            });
        }
        self.check_with(
            manual,
            || match &current {
                Some(v) => check(&config, v).map_err(|e| e.to_string()),
                None => Err("the running version is not semver".into()),
            },
            |update| download(&config, update, |_, _| {}, || {}).map_err(|e| e.to_string()),
        )
    }

    /// [`Self::check_now`] with the network supplied: `check` asks for a
    /// newer release, `download` fetches and verifies it.
    pub fn check_with(
        &self,
        manual: bool,
        check: impl FnOnce() -> Result<Option<Update>, String>,
        download: impl FnOnce(&Update) -> Result<Vec<u8>, String>,
    ) -> Option<Said> {
        let said = self.run_check(manual, check, download);
        // A check has completed (or was refused): keep the settings now.
        self.persist(&lock(&self.settings));
        said
    }

    /// A check by a copy that only says what is out, with the network
    /// supplied: the version that is newer, if one is.
    fn announce_with(
        &self,
        manual: bool,
        newer: impl FnOnce() -> Result<Option<String>, String>,
    ) -> Option<Said> {
        if let Some(said) = self.refuse(manual) {
            return said;
        }
        if lock(&self.machine).start_check(manual) != Start::Check {
            return None;
        }
        let found = newer();
        if let Ok(found) = &found {
            *lock(&self.out) = found.clone();
        }
        let said = lock(&self.machine).announced(found);
        self.show_what_is_out();
        self.persist(&lock(&self.settings));
        said
    }

    /// Idle, but a newer version is known to be out: say that instead.
    fn show_what_is_out(&self) {
        let mut machine = lock(&self.machine);
        if machine.phase == Phase::Idle
            && let Some(version) = lock(&self.out).clone()
        {
            machine.phase = Phase::Available { version };
        }
    }

    /// A build that can't update itself: `Some`, with the answer for a
    /// person who asked.
    fn refuse(&self, manual: bool) -> Option<Option<Said>> {
        let reason = self.unavailable.as_ref()?;
        Some(
            manual
                .then(|| {
                    let mut m = lock(&self.machine);
                    m.phase = Phase::Checking { manual: true };
                    m.checked(Err(format!("This copy can't update itself: {reason}.")))
                        .1
                })
                .flatten(),
        )
    }

    fn run_check(
        &self,
        manual: bool,
        check: impl FnOnce() -> Result<Option<Update>, String>,
        download: impl FnOnce(&Update) -> Result<Vec<u8>, String>,
    ) -> Option<Said> {
        if let Some(said) = self.refuse(manual) {
            return said;
        }
        if lock(&self.machine).start_check(manual) != Start::Check {
            return None;
        }
        if self
            .location
            .as_ref()
            .is_some_and(|probe| probe() == Writability::ReadOnly)
        {
            return lock(&self.machine).read_only();
        }
        // An offer lower than the highest one ever accepted is refused
        // before anything is downloaded.
        let found = check().and_then(|u| match u {
            Some(u) => match crate::manifest::parse_version(&u.version) {
                Ok(v) => match lock(&self.high_water).admit(&v) {
                    Ok(()) => Ok(Some(u)),
                    Err(rollback) => Err(rollback.to_string()),
                },
                Err(_) => Err(format!(
                    "The update's version {:?} is not semver.",
                    u.version
                )),
            },
            None => Ok(None),
        });
        let version = match &found {
            Ok(u) => Ok(u.as_ref().map(|u| u.version.clone())),
            Err(e) => Err(e.clone()),
        };
        let (fetch, said) = lock(&self.machine).checked(version);
        let (true, Ok(Some(update))) = (fetch, found) else {
            return said;
        };
        match download(&update) {
            Ok(bytes) => {
                // Signed and verified: now it counts as accepted.
                if let Ok(v) = crate::manifest::parse_version(&update.version)
                    && let Err(e) = lock(&self.high_water).record(&v)
                {
                    eprintln!("method-update: could not keep the highest version offered: {e}");
                }
                *lock(&self.pending) = Some((update, bytes));
                lock(&self.machine).downloaded(Ok(()))
            }
            Err(e) => lock(&self.machine).downloaded(Err(e)),
        }
    }

    /// The person has seen a failure: back to idle.
    pub fn dismiss(&self) {
        lock(&self.machine).dismiss();
        self.show_what_is_out();
    }

    /// The update downloaded and verified, waiting for a restart.
    pub fn ready(&self) -> Option<Update> {
        lock(&self.pending).as_ref().map(|(u, _)| u.clone())
    }

    /// "Restart to update": swap `bundle` for the ready update
    /// ([`install_app`], with this app's bundle names). On success the app
    /// restarts into [`Installed::bundle`] ([`crate::restart::relaunch`])
    /// and exits. On failure the update stays ready for another try.
    pub fn install_ready(
        &self,
        bundle: &Path,
        admin: Admin<'_>,
    ) -> Result<Installed, InstallError> {
        if lock(&self.machine).start_install().is_none() {
            return Err(InstallError::NothingReady);
        }
        let pending = lock(&self.pending).take();
        let result = match &pending {
            Some((_, bytes)) => install_app(bytes, bundle, &self.app.bundle, admin),
            None => Err(InstallError::NothingReady),
        };
        if result.is_err() {
            *lock(&self.pending) = pending;
            lock(&self.machine).install_failed();
        }
        result
    }

    /// True once, on the first launch of a newer version: show What's New
    /// now. Remembers that it was shown.
    pub fn take_whats_new(&self) -> bool {
        let due = std::mem::take(&mut *lock(&self.whats_new));
        if due {
            let mut s = lock(&self.settings);
            s.seen = Some(self.current.clone());
            self.persist(&s);
        }
        due
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use base64::Engine;

    fn key() -> String {
        let kp = minisign::KeyPair::generate_unencrypted_keypair().unwrap();
        base64::engine::general_purpose::STANDARD.encode(kp.pk.to_box().unwrap().to_string())
    }

    fn app(pubkey: &str) -> AppConfig {
        let pubkey: &'static str = Box::leak(pubkey.to_string().into_boxed_str());
        AppConfig::new(
            "Method Example",
            "Method Example.app",
            "method-example-update/1.0.0",
            crate::Baked::release(
                "https://github.com/example/app/releases/latest/download/latest.json",
                pubkey,
            ),
        )
    }

    fn update(v: &str) -> Update {
        Update {
            current_version: "1.0.0".into(),
            version: v.into(),
            body: None,
            date: None,
            target: "darwin-aarch64".into(),
            download_url: "https://github.com/x".into(),
            signature: "s".into(),
            raw_json: serde_json::Value::Null,
        }
    }

    #[test]
    fn the_schedule_is_two_minutes_then_every_six_hours() {
        let t0 = Instant::now();
        let mut s = Schedule::starting(t0);
        assert!(!s.due(t0));
        assert!(!s.due(t0 + Duration::from_secs(119)));
        assert!(s.due(t0 + FIRST_CHECK));
        assert!(!s.due(t0 + FIRST_CHECK + Duration::from_secs(60)));
        assert!(s.due(t0 + FIRST_CHECK + CHECK_EVERY));
        // A Mac asleep for a day checks once on waking, then waits again.
        let woke = t0 + Duration::from_secs(30 * 60 * 60);
        assert!(s.due(woke));
        assert!(!s.due(woke + Duration::from_secs(1)));
        assert_eq!(s.next(), woke + CHECK_EVERY);
    }

    #[test]
    fn automatic_checks_are_quiet() {
        let mut m = Machine::default();
        assert_eq!(m.start_check(false), Start::Check);
        assert_eq!(m.checked(Err("offline".into())), (false, None));
        assert_eq!(m.phase, Phase::Idle, "no failure shown");
        assert_eq!(m.start_check(false), Start::Check);
        assert_eq!(m.checked(Ok(None)), (false, None));
        assert_eq!(m.start_check(false), Start::Check);
        assert_eq!(m.checked(Ok(Some("1.1.0".into()))), (true, None));
        assert_eq!(m.downloaded(Err("bad signature".into())), None);
        assert_eq!(m.phase, Phase::Idle);
    }

    #[test]
    fn a_check_the_person_asked_for_answers() {
        let mut m = Machine::default();
        assert_eq!(m.start_check(true), Start::Check);
        assert_eq!(m.checked(Ok(None)), (false, Some(Said::Current)));
        assert_eq!(m.start_check(true), Start::Check);
        assert_eq!(
            m.checked(Err("offline".into())),
            (false, Some(Said::Failed))
        );
        assert_eq!(
            m.phase,
            Phase::Failed {
                message: "offline".into()
            }
        );
        let st = m.status(true, true, None);
        assert_eq!(
            (st.phase, st.message.as_deref()),
            ("failed", Some("offline"))
        );
        // A failure doesn't block the next check; dismissing clears it.
        assert_eq!(m.start_check(false), Start::Check);
        m.phase = Phase::Failed {
            message: "x".into(),
        };
        m.dismiss();
        assert_eq!(m.phase, Phase::Idle);
        // An automatic check under way becomes asked-for when the person
        // asks during it, so its end is reported.
        assert_eq!(m.start_check(false), Start::Check);
        assert_eq!(m.start_check(true), Start::Busy);
        assert_eq!(m.checked(Ok(Some("1.1.0".into()))), (true, None));
        assert_eq!(m.downloaded(Err("x".into())), Some(Said::Failed));
    }

    #[test]
    fn ready_then_installing_and_a_failed_install_stays_ready() {
        let mut m = Machine::default();
        m.start_check(false);
        m.checked(Ok(Some("1.1.0".into())));
        assert_eq!(m.downloaded(Ok(())), None);
        assert!(m.is_ready());
        assert_eq!(m.start_check(true), Start::Ready);
        assert_eq!(m.status(true, true, None).phase, "ready");
        assert_eq!(m.start_install().as_deref(), Some("1.1.0"));
        assert_eq!(m.status(true, true, None).phase, "installing");
        assert_eq!(m.install_failed(), Said::InstallFailed);
        assert!(m.is_ready());
    }

    #[test]
    fn whats_new_once_after_an_update() {
        assert_eq!(whats_new_due(None, "1.0.0"), (false, Some("1.0.0".into())));
        assert_eq!(whats_new_due(Some("0.9.0"), "1.0.0"), (true, None));
        assert_eq!(whats_new_due(Some("1.0.0"), "1.0.0"), (false, None));
        assert_eq!(
            whats_new_due(Some("1.1.0"), "1.0.0"),
            (false, Some("1.0.0".into()))
        );
        assert_eq!(whats_new_due(Some("v0.9.0"), "1.0.0"), (true, None));
        assert_eq!(whats_new_due(Some("0.9.0"), "dev"), (false, None));
    }

    const PAGE: &str = "https://methodexample.com/";

    fn announcer(settings: Option<PathBuf>) -> Updater {
        Updater::new(app(&key()), "1.0.0", settings, Instant::now()).announcing_anywhere(PAGE)
    }

    #[test]
    fn only_a_copy_that_installs_nothing_announces() {
        let u = Updater::new(app(&key()), "1.0.0", None, Instant::now()).announcing(PAGE);
        let mac = cfg!(target_os = "macos");
        assert_eq!(u.download_page().is_none(), mac);
        let u = Updater::new(app(&key()), "1.0.0", None, Instant::now());
        assert_eq!(u.download_page(), None, "only when asked for");
        let plain = u.announcing_anywhere("http://methodexample.com/");
        assert_eq!(plain.download_page(), None, "https only");
    }

    #[test]
    fn a_newer_version_is_announced_and_stays_announced() {
        let u = announcer(None);
        assert_eq!(u.announce_with(false, || Ok(Some("1.1.0".into()))), None);
        let st = u.status(None);
        assert_eq!(
            (st.phase, st.version.as_deref()),
            ("available", Some("1.1.0"))
        );
        assert_eq!(u.download_page(), Some(PAGE));
        assert!(u.ready().is_none(), "nothing was downloaded");
        assert!(matches!(
            u.install_ready(Path::new("/x"), &|_, _| unreachable!()),
            Err(InstallError::NothingReady)
        ));
        // A quiet look under way, or one that fails, doesn't take it away.
        u.announce_with(false, || {
            assert_eq!(u.status(None).phase, "available");
            Err("offline".into())
        });
        assert_eq!(u.status(None).phase, "available");
        // Nor does a failure the person asked about, once they've seen it.
        assert_eq!(
            u.announce_with(true, || Err("offline".into())),
            Some(Said::Failed)
        );
        assert_eq!(u.status(None).phase, "failed");
        u.dismiss();
        assert_eq!(u.status(None).phase, "available");
        // A release that was pulled does.
        assert_eq!(u.announce_with(true, || Ok(None)), Some(Said::Current));
        assert_eq!(u.status(None).phase, "idle");
    }

    #[test]
    fn announcing_keeps_the_schedule_and_the_switch() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("updates.json");
        let u = announcer(Some(file.clone()));
        let t0 = Instant::now();
        assert!(!u.due(t0));
        assert!(u.due(t0 + FIRST_CHECK));
        assert_eq!(
            u.announce_with(false, || Err("offline".into())),
            None,
            "quiet"
        );
        u.set_automatic(false).unwrap();
        assert!(!announcer(Some(file)).due(t0 + FIRST_CHECK + CHECK_EVERY));
    }

    #[test]
    fn settings_default_on_and_are_kept() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("updates.json");
        assert_eq!(Settings::load(&file), Settings::default());
        assert!(Settings::default().automatic, "on by default");
        std::fs::write(&file, "not json").unwrap();
        assert!(Settings::load(&file).automatic);
        std::fs::write(&file, r#"{"seen":"1.0.0"}"#).unwrap();
        assert!(Settings::load(&file).automatic, "a missing switch is on");
        let off = Settings {
            automatic: false,
            seen: Some("1.0.0".into()),
        };
        off.save(&file).unwrap();
        assert_eq!(Settings::load(&file), off);
    }

    #[test]
    fn an_unreadable_settings_file_is_never_written_over() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("updates.json");
        // A stored "no" this build can't read (written by a later version,
        // or damaged): the default applies for this run only.
        std::fs::write(&file, "{\"automatic\": false, ").unwrap();
        assert!(Settings::read(&file).is_err());
        assert_eq!(Settings::read(&dir.path().join("none.json")).unwrap(), None);
        let u = Updater::new(app(&key()), "1.0.0", Some(file.clone()), Instant::now());
        assert!(u.automatic(), "the default, in memory");
        u.check_with(false, || Ok(None), |_| unreachable!());
        u.check_with(true, || Err("offline".into()), |_| unreachable!());
        u.take_whats_new();
        assert_eq!(
            std::fs::read_to_string(&file).unwrap(),
            "{\"automatic\": false, ",
            "kept as it was"
        );
        // Only the person's own choice is written.
        u.set_automatic(false).unwrap();
        assert!(!Settings::load(&file).automatic);
    }

    #[test]
    fn nothing_is_written_until_a_check_completes_and_the_app_s_value_comes_first() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("updates.json");
        // First run: the app knows the person said no in its previous
        // version, and says so before anything is written.
        let u = Updater::new(app(&key()), "1.0.0", Some(file.clone()), Instant::now())
            .with_initial_automatic(false);
        assert!(!file.exists(), "nothing written on construction");
        assert!(!u.automatic());
        u.check_with(true, || Ok(None), |_| unreachable!());
        assert_eq!(
            Settings::read(&file).unwrap(),
            Some(Settings {
                automatic: false,
                seen: Some("1.0.0".into())
            })
        );
        // Once a value is stored, the app's initial value no longer applies.
        let again = Updater::new(app(&key()), "1.0.0", Some(file.clone()), Instant::now())
            .with_initial_automatic(true);
        assert!(!again.automatic());
    }

    #[test]
    fn the_updater_keeps_the_switch_and_what_s_new() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("sub/updates.json");
        let k = key();
        let t0 = Instant::now();
        let u = Updater::new(app(&k), "1.0.0", Some(file.clone()), t0);
        assert!(u.unavailable().is_none(), "{:?}", u.unavailable());
        assert!(u.automatic());
        assert!(!u.take_whats_new(), "a first run is not an update");
        u.set_automatic(false).unwrap();
        assert_eq!(Settings::load(&file).seen.as_deref(), Some("1.0.0"));
        assert!(!u.due(t0 + FIRST_CHECK), "off: never due");

        let u = Updater::new(app(&k), "1.1.0", Some(file.clone()), t0);
        assert!(!u.automatic(), "the switch is remembered");
        assert!(u.take_whats_new());
        assert!(!u.take_whats_new(), "once");
        assert_eq!(Settings::load(&file).seen.as_deref(), Some("1.1.0"));
        u.set_automatic(true).unwrap();
        assert!(!u.due(t0));
        assert!(u.due(t0 + FIRST_CHECK));
        assert!(!u.due(t0 + FIRST_CHECK + TICK));
    }

    #[test]
    fn the_updater_runs_a_check_and_keeps_the_download() {
        let u = Updater::new(app(&key()), "1.0.0", None, Instant::now());
        // Automatic and failing: silent.
        assert_eq!(
            u.check_with(false, || Err("offline".into()), |_| unreachable!()),
            None
        );
        assert_eq!(u.phase(), Phase::Idle);
        // Asked for and failing: reported.
        assert_eq!(
            u.check_with(true, || Err("offline".into()), |_| unreachable!()),
            Some(Said::Failed)
        );
        assert_eq!(u.status(None).phase, "failed");
        u.dismiss();
        // Asked for and current.
        assert_eq!(
            u.check_with(true, || Ok(None), |_| unreachable!()),
            Some(Said::Current)
        );
        // Found, but the download didn't verify: silent when automatic.
        assert_eq!(
            u.check_with(false, || Ok(Some(update("1.1.0"))), |_| Err("bad".into())),
            None
        );
        assert!(u.ready().is_none());
        // Found and downloaded.
        assert_eq!(
            u.check_with(false, || Ok(Some(update("1.1.0"))), |_| Ok(vec![1, 2])),
            None
        );
        assert_eq!(u.ready().map(|r| r.version).as_deref(), Some("1.1.0"));
        let st = u.status(None);
        assert_eq!((st.phase, st.version.as_deref()), ("ready", Some("1.1.0")));
        // Nothing more is checked while an update waits.
        assert_eq!(
            u.check_with(true, || unreachable!(), |_| unreachable!()),
            None
        );
    }

    #[test]
    fn a_failed_install_keeps_the_update_ready() {
        let apps = tempfile::tempdir().unwrap();
        let bundle = apps.path().join("Method Example.app");
        std::fs::create_dir_all(bundle.join("Contents")).unwrap();
        let u = Updater::new(app(&key()), "1.0.0", None, Instant::now());
        let no_admin = |_: &Path, _: &Path| -> Result<(), InstallError> { unreachable!() };
        assert!(matches!(
            u.install_ready(&bundle, &no_admin),
            Err(InstallError::NothingReady)
        ));
        u.check_with(
            false,
            || Ok(Some(update("1.1.0"))),
            |_| Ok(b"not gzip".to_vec()),
        );
        let err = u.install_ready(&bundle, &no_admin).unwrap_err();
        assert_eq!(err.to_string(), "The update is not a gzip archive.");
        assert_eq!(u.status(None).phase, "ready");
        assert!(u.ready().is_some(), "still there for another try");
        assert!(bundle.join("Contents").is_dir(), "the old bundle untouched");
    }

    #[test]
    fn a_read_only_location_is_said_before_anything_is_fetched() {
        use crate::install::Writability;
        let u = Updater::new(app(&key()), "1.0.0", None, Instant::now())
            .with_location_probe(|| Writability::ReadOnly);
        // Neither the check nor the download runs.
        assert_eq!(
            u.check_with(false, || unreachable!(), |_| unreachable!()),
            None
        );
        assert_eq!(u.phase(), Phase::ReadOnly);
        let st = u.status(None);
        assert_eq!(st.phase, "read-only");
        assert_eq!(
            st.message.as_deref(),
            Some("Move Method Example to the Applications folder to get updates.")
        );
        assert_eq!(
            u.check_with(true, || unreachable!(), |_| unreachable!()),
            Some(Said::ReadOnly)
        );
        // Moved somewhere writable: checks run again.
        let u = Updater::new(app(&key()), "1.0.0", None, Instant::now())
            .with_location_probe(|| Writability::NeedsAdmin);
        assert_eq!(
            u.check_with(true, || Ok(None), |_| unreachable!()),
            Some(Said::Current)
        );
    }

    #[test]
    fn an_offer_lower_than_the_highest_accepted_is_refused() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("updates.json");
        let mark = dir.path().join("updates.high-water.json");
        let k = key();
        // 1.4.0 offered and verified, but never installed.
        let u = Updater::new(app(&k), "1.0.0", Some(file.clone()), Instant::now());
        u.check_with(false, || Ok(Some(update("1.4.0"))), |_| Ok(vec![1]));
        assert!(mark.is_file(), "kept beside the settings");
        // A later run, still on 1.0.0, is offered the older 1.3.0.
        let u = Updater::new(app(&k), "1.0.0", Some(file.clone()), Instant::now());
        assert_eq!(
            u.check_with(true, || Ok(Some(update("1.3.0"))), |_| unreachable!()),
            Some(Said::Failed)
        );
        let st = u.status(None);
        assert!(
            st.message
                .as_deref()
                .unwrap()
                .contains("older than version 1.4.0"),
            "{st:?}"
        );
        u.dismiss();
        // Automatic: refused silently, nothing downloaded.
        assert_eq!(
            u.check_with(false, || Ok(Some(update("1.3.0"))), |_| unreachable!()),
            None
        );
        assert!(u.ready().is_none());
        // The same release again, and anything newer, still pass.
        u.check_with(false, || Ok(Some(update("1.4.0"))), |_| Ok(vec![1]));
        assert_eq!(u.ready().map(|r| r.version).as_deref(), Some("1.4.0"));
    }

    #[test]
    fn an_offer_whose_download_fails_is_not_remembered() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("updates.json");
        let u = Updater::new(app(&key()), "1.0.0", Some(file.clone()), Instant::now());
        // A tampered manifest announcing 99.0.0 fails its signature check.
        u.check_with(false, || Ok(Some(update("99.0.0"))), |_| Err("bad".into()));
        assert!(!dir.path().join("updates.high-water.json").exists());
        u.check_with(false, || Ok(Some(update("1.1.0"))), |_| Ok(vec![1]));
        assert!(u.ready().is_some(), "updates are not frozen");
    }

    #[test]
    fn a_missing_or_damaged_high_water_file_is_no_mark() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("updates.json");
        let mark = dir.path().join("updates.high-water.json");
        std::fs::write(&mark, "{\"highest\": \"nonsense").unwrap();
        let u = Updater::new(app(&key()), "1.0.0", Some(file.clone()), Instant::now());
        u.check_with(false, || Ok(Some(update("1.1.0"))), |_| Ok(vec![1]));
        assert!(u.ready().is_some());
        assert_eq!(
            crate::highwater::HighWater::read(&mark),
            Some(Version::new(1, 1, 0)),
            "written over with a good mark"
        );
        // Missing: a fresh folder takes any newer offer.
        let fresh = tempfile::tempdir().unwrap();
        let u = Updater::new(
            app(&key()),
            "1.0.0",
            Some(fresh.path().join("updates.json")),
            Instant::now(),
        );
        u.check_with(false, || Ok(Some(update("1.0.1"))), |_| Ok(vec![1]));
        assert!(u.ready().is_some());
    }

    #[test]
    fn a_build_that_cannot_update_never_checks() {
        let u = Updater::new(app("placeholder"), "1.0.0", None, Instant::now());
        assert!(u.unavailable().unwrap().starts_with("no updater key"));
        assert!(!u.due(Instant::now() + FIRST_CHECK));
        assert_eq!(
            u.check_with(false, || unreachable!(), |_| unreachable!()),
            None
        );
        assert_eq!(
            u.check_with(true, || unreachable!(), |_| unreachable!()),
            Some(Said::Failed)
        );
        let st = u.status(None);
        assert!(!st.available);
        assert!(
            st.message
                .unwrap()
                .starts_with("This copy can't update itself")
        );

        let dev = Updater::new(app(&key()), "dev", None, Instant::now());
        assert!(dev.unavailable().unwrap().contains("not semver"));
    }
}
