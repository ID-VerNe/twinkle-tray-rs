//! Power, sleep/resume, lid state, idle tracking, and Win32 notification helpers.

use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

/// Laptop lid state reported by Windows `GUID_LIDSWITCH_STATE_CHANGE`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum LidState {
    Closed,
    Open,
    #[default]
    Unknown,
}

/// Console display power state reported by `GUID_CONSOLE_DISPLAY_STATE`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum DisplayState {
    Off,
    On,
    Dimmed,
    #[default]
    Unknown,
}

/// Active system power source reported by Windows power notifications / `GetSystemPowerStatus`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum PowerSource {
    Ac,
    Battery,
    #[default]
    Unknown,
}

/// Snapshot of system power status from `GetSystemPowerStatus`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct PowerStatus {
    pub source: PowerSource,
    pub battery_percent: Option<u8>,
    pub battery_saver: bool,
}

/// High-level power/display events decoded from Win32 window messages.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PowerEvent {
    Suspend,
    ResumeAutomatic,
    ResumeSuspend,
    LidStateChanged(LidState),
    DisplayStateChanged(DisplayState),
    PowerSourceChanged(PowerSource),
    ExternalBrightnessChanged(u8),
}

/// Pure helper decoding `GUID_ACDC_POWER_SOURCE` `DWORD` payload into [`PowerSource`].
/// Matches Windows `PoAc` (0), `PoDc` (1), and `PoHot` (2).
pub const fn decode_acdc_power_source(data: u32) -> PowerSource {
    match data {
        0 => PowerSource::Ac,
        1 | 2 => PowerSource::Battery,
        _ => PowerSource::Unknown,
    }
}

/// Pure helper decoding `GUID_VIDEO_CURRENT_MONITOR_BRIGHTNESS` `DWORD` payload into `0..=100`.
pub const fn decode_external_brightness(data: u32) -> u8 {
    if data > 100 {
        100
    } else {
        data as u8
    }
}

/// Windows session state transitions decoded from `WM_WTSSESSION_CHANGE`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SessionEvent {
    Locked,
    Unlocked,
    ConsoleConnected,
    ConsoleDisconnected,
    RemoteConnected,
    RemoteDisconnected,
}

/// Monitor device interface arrivals/removals decoded from `WM_DEVICECHANGE`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DeviceEvent {
    MonitorArrived,
    MonitorRemoved,
}

/// Unified system lifecycle events driving automation pause/resume and wake retries.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LifecycleEvent {
    Power(PowerEvent),
    Session(SessionEvent),
    Device(DeviceEvent),
    DisplayChange,
}

/// Bounded retry delays (in milliseconds) after wake, unlock, or monitor hotplug
/// so slow DDC/CI displays finish powering up and report accurate state.
pub const WAKE_RETRY_DELAYS_MS: &[u32] = &[1_500, 4_000, 8_000];

/// Side-effect directives emitted by [`LifecycleState::handle_event`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct LifecycleActions {
    pub sync_automation_timer: bool,
    pub cancel_transitions: bool,
    pub cancel_wake_retries: bool,
    pub schedule_wake_retry_ms: Option<u32>,
    pub arm_wake_catchup: bool,
    pub arm_auto_apply: bool,
    pub apply_power_profile: Option<PowerSource>,
    pub trigger_refresh: bool,
    pub reset_idle_dimming: bool,
}

/// Pure, cross-platform state machine tracking Modern Standby, sleep, session lock/RDP,
/// power source transitions, and bounded wake/hotplug refresh retries.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct LifecycleState {
    suspended: bool,
    display_off: bool,
    session_locked: bool,
    session_disconnected: bool,
    power_source: PowerSource,
    wake_retry_step: Option<usize>,
}

impl LifecycleState {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn is_suspended(&self) -> bool {
        self.suspended
    }

    pub fn is_display_off(&self) -> bool {
        self.display_off
    }

    pub fn is_session_locked(&self) -> bool {
        self.session_locked
    }

    pub fn is_session_disconnected(&self) -> bool {
        self.session_disconnected
    }

    pub fn power_source(&self) -> PowerSource {
        self.power_source
    }

    pub fn set_initial_power_source(&mut self, source: PowerSource) {
        self.power_source = source;
    }

    pub fn has_pending_wake_retries(&self) -> bool {
        self.wake_retry_step.is_some()
    }

    /// Returns `true` when background automation ticks, transitions, and light-sensor
    /// polling should be paused.
    pub fn is_automation_paused(&self, disable_on_lock_screen: bool) -> bool {
        self.suspended
            || self.display_off
            || self.session_disconnected
            || (disable_on_lock_screen && self.session_locked)
    }

    /// Returns `true` when hotkey brightness changes should be suppressed.
    pub fn is_hotkey_suppressed(&self, disable_on_lock_screen: bool) -> bool {
        self.is_automation_paused(disable_on_lock_screen)
    }

    fn schedule_retries(&mut self, actions: &mut LifecycleActions) {
        if self.wake_retry_step.is_none()
            && !self.suspended
            && !self.display_off
            && !self.session_disconnected
            && let Some(&first_delay) = WAKE_RETRY_DELAYS_MS.first()
        {
            self.wake_retry_step = Some(0);
            actions.schedule_wake_retry_ms = Some(first_delay);
        }
    }

    fn cancel_retries(&mut self, actions: &mut LifecycleActions) {
        if self.wake_retry_step.take().is_some() {
            actions.cancel_wake_retries = true;
        }
    }

    /// Processes a [`LifecycleEvent`] and returns the required side-effect directives.
    pub fn handle_event(
        &mut self,
        event: LifecycleEvent,
        disable_on_lock_screen: bool,
        check_time_after_sleep: bool,
    ) -> LifecycleActions {
        let was_paused = self.is_automation_paused(disable_on_lock_screen);
        let mut actions = LifecycleActions::default();

        match event {
            LifecycleEvent::Power(PowerEvent::Suspend) => {
                self.suspended = true;
                actions.cancel_transitions = true;
                actions.reset_idle_dimming = true;
                self.cancel_retries(&mut actions);
            }
            LifecycleEvent::Power(PowerEvent::ResumeAutomatic | PowerEvent::ResumeSuspend) => {
                self.suspended = false;
                self.display_off = false;
                actions.trigger_refresh = true;
                actions.arm_auto_apply = true;
                self.schedule_retries(&mut actions);
                if check_time_after_sleep {
                    actions.arm_wake_catchup = true;
                }
            }
            LifecycleEvent::Power(PowerEvent::DisplayStateChanged(DisplayState::Off)) => {
                self.display_off = true;
                actions.cancel_transitions = true;
                actions.reset_idle_dimming = true;
                self.cancel_retries(&mut actions);
            }
            LifecycleEvent::Power(PowerEvent::DisplayStateChanged(DisplayState::On)) => {
                let woke = self.display_off || self.suspended;
                self.display_off = false;
                self.suspended = false;
                if woke {
                    actions.trigger_refresh = true;
                    actions.arm_auto_apply = true;
                    self.schedule_retries(&mut actions);
                    if check_time_after_sleep {
                        actions.arm_wake_catchup = true;
                    }
                }
            }
            LifecycleEvent::Power(PowerEvent::PowerSourceChanged(source)) => {
                let changed = source != PowerSource::Unknown && self.power_source != source;
                if source != PowerSource::Unknown {
                    self.power_source = source;
                }
                if changed && !self.is_automation_paused(disable_on_lock_screen) {
                    actions.apply_power_profile = Some(source);
                    actions.trigger_refresh = true;
                    self.schedule_retries(&mut actions);
                }
            }
            LifecycleEvent::DisplayChange | LifecycleEvent::Device(DeviceEvent::MonitorArrived) => {
                if !self.suspended && !self.display_off && !self.session_disconnected {
                    actions.trigger_refresh = true;
                    actions.arm_auto_apply = true;
                    self.schedule_retries(&mut actions);
                }
            }
            LifecycleEvent::Device(DeviceEvent::MonitorRemoved) => {
                if !self.suspended && !self.display_off && !self.session_disconnected {
                    actions.trigger_refresh = true;
                    self.schedule_retries(&mut actions);
                }
            }
            LifecycleEvent::Power(
                PowerEvent::DisplayStateChanged(DisplayState::Dimmed | DisplayState::Unknown)
                | PowerEvent::LidStateChanged(_)
                | PowerEvent::ExternalBrightnessChanged(_),
            ) => {}
            LifecycleEvent::Session(SessionEvent::Locked) => {
                self.session_locked = true;
                if disable_on_lock_screen {
                    actions.cancel_transitions = true;
                    actions.reset_idle_dimming = true;
                }
                self.cancel_retries(&mut actions);
            }
            LifecycleEvent::Session(SessionEvent::Unlocked) => {
                self.session_locked = false;
                if !self.suspended && !self.display_off && !self.session_disconnected {
                    actions.trigger_refresh = true;
                    actions.arm_auto_apply = true;
                    self.schedule_retries(&mut actions);
                }
            }
            LifecycleEvent::Session(
                SessionEvent::ConsoleDisconnected | SessionEvent::RemoteDisconnected,
            ) => {
                self.session_disconnected = true;
                actions.cancel_transitions = true;
                actions.reset_idle_dimming = true;
                self.cancel_retries(&mut actions);
            }
            LifecycleEvent::Session(
                SessionEvent::ConsoleConnected | SessionEvent::RemoteConnected,
            ) => {
                self.session_disconnected = false;
                if !self.suspended && !self.display_off {
                    actions.trigger_refresh = true;
                    self.schedule_retries(&mut actions);
                }
            }
        }

        let now_paused = self.is_automation_paused(disable_on_lock_screen);
        if was_paused != now_paused {
            actions.sync_automation_timer = true;
        }
        actions
    }

    /// Advances the bounded wake-retry sequence when the Win32 retry timer fires.
    /// Returns `(should_trigger_refresh, next_timer_delay_ms)`.
    pub fn on_wake_retry_timer(&mut self) -> (bool, Option<u32>) {
        if self.suspended || self.display_off || self.session_disconnected {
            self.wake_retry_step = None;
            return (false, None);
        }
        let Some(step) = self.wake_retry_step else {
            return (false, None);
        };
        let next_step = step + 1;
        if let Some(&next_delay) = WAKE_RETRY_DELAYS_MS.get(next_step) {
            self.wake_retry_step = Some(next_step);
            (true, Some(next_delay))
        } else {
            self.wake_retry_step = None;
            (true, None)
        }
    }
}

/// Idle transition emitted by [`IdleTracker`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum IdleTransition {
    EnteredIdle,
    ExitedIdle,
}

/// Tracks whether the user has been idle longer than a configured threshold.
#[derive(Debug, Clone)]
pub struct IdleTracker {
    threshold_ms: u32,
    is_idle: bool,
}

impl IdleTracker {
    pub fn new(threshold_ms: u32) -> Self {
        Self {
            threshold_ms,
            is_idle: false,
        }
    }

    pub fn is_idle(&self) -> bool {
        self.is_idle
    }

    pub fn set_threshold_ms(&mut self, threshold_ms: u32) {
        self.threshold_ms = threshold_ms;
    }

    pub fn reset(&mut self) {
        self.is_idle = false;
    }

    /// Update tracker with current system idle duration (ms) and return any state transition.
    pub fn update(&mut self, idle_duration_ms: u32) -> Option<IdleTransition> {
        let now_idle = self.threshold_ms > 0 && idle_duration_ms >= self.threshold_ms;
        if now_idle && !self.is_idle {
            self.is_idle = true;
            Some(IdleTransition::EnteredIdle)
        } else if !now_idle && self.is_idle {
            self.is_idle = false;
            Some(IdleTransition::ExitedIdle)
        } else {
            None
        }
    }
}

/// Action emitted by [`IdleDimmingController::poll`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum IdleDimmingAction {
    None,
    /// Dim only the listed `(monitor_id, target_brightness)` displays (`0..=100`)
    /// whose current brightness exceeded `idle_brightness`.
    DimMonitors(Vec<(String, u8)>),
    /// Restore previously captured `(monitor_id, brightness)` levels upon exiting idle.
    Restore(Vec<(String, u8)>),
}

/// Pure-Rust idle dimming state machine coordinating [`IdleTracker`], pre-idle
/// brightness snapshots, fullscreen/media blocking, and clean manual override exit.
#[derive(Debug, Clone)]
pub struct IdleDimmingController {
    tracker: IdleTracker,
    dimmed: bool,
    saved_brightness: BTreeMap<String, u8>,
    blocked_baseline_ms: Option<u32>,
}

impl Default for IdleDimmingController {
    fn default() -> Self {
        Self::new()
    }
}

impl IdleDimmingController {
    pub fn new() -> Self {
        Self {
            tracker: IdleTracker::new(0),
            dimmed: false,
            saved_brightness: BTreeMap::new(),
            blocked_baseline_ms: None,
        }
    }

    /// Returns `true` while displays are currently dimmed due to user inactivity.
    pub fn is_dimmed(&self) -> bool {
        self.dimmed
    }

    /// Returns the saved pre-idle brightness snapshot, if any.
    pub fn saved_snapshot(&self) -> &BTreeMap<String, u8> {
        &self.saved_brightness
    }

    /// Clears all idle dimming state, snapshots, and media/fullscreen block baselines
    /// (for example on suspend, display-off, lock-pause, or when a schedule rule applies).
    pub fn reset(&mut self) {
        self.dimmed = false;
        self.saved_brightness.clear();
        self.tracker.reset();
        self.blocked_baseline_ms = None;
    }

    /// Consumes and returns the saved pre-idle brightness snapshot if currently dimmed,
    /// resetting controller state so graceful shutdown can restore monitors once.
    pub fn take_restore_snapshot(&mut self) -> Vec<(String, u8)> {
        if !self.dimmed {
            return Vec::new();
        }
        self.dimmed = false;
        self.tracker.reset();
        self.blocked_baseline_ms = None;
        std::mem::take(&mut self.saved_brightness)
            .into_iter()
            .collect()
    }

    /// Exits idle-dimmed state cleanly when the user manually adjusts brightness
    /// while dimmed, discarding the stale snapshot so the user's new brightness is preserved.
    pub fn on_manual_brightness_change(&mut self) -> bool {
        if !self.dimmed {
            return false;
        }
        self.reset();
        true
    }

    /// Advances the idle dimming state machine given current idle duration (ms),
    /// settings, fullscreen/media block flag, and active monitor `(id, brightness)` pairs.
    pub fn poll(
        &mut self,
        idle_duration_ms: u32,
        enabled: bool,
        timeout_minutes: u32,
        blocked: bool,
        current_monitors: &[(String, u8)],
        idle_brightness: u8,
    ) -> IdleDimmingAction {
        if !enabled {
            self.blocked_baseline_ms = None;
            self.tracker.reset();
            if self.dimmed {
                self.dimmed = false;
                let restore: Vec<(String, u8)> = std::mem::take(&mut self.saved_brightness)
                    .into_iter()
                    .collect();
                return IdleDimmingAction::Restore(restore);
            }
            return IdleDimmingAction::None;
        }

        let threshold_ms = timeout_minutes.max(1).saturating_mul(60_000);
        self.tracker.set_threshold_ms(threshold_ms);

        // If blocked (fullscreen/media) while not yet dimmed, record the current idle
        // duration as a baseline so displays wait a full timeout after unblocking.
        if blocked && !self.dimmed {
            self.blocked_baseline_ms = Some(idle_duration_ms);
            self.tracker.reset();
            return IdleDimmingAction::None;
        }

        let effective_idle_ms = if let Some(baseline) = self.blocked_baseline_ms {
            if idle_duration_ms < baseline {
                // Real user input lowered idle_duration_ms (or 32-bit tick wrapped);
                // clear the stale baseline and measure directly from idle_duration_ms.
                self.blocked_baseline_ms = None;
                idle_duration_ms
            } else {
                idle_duration_ms.saturating_sub(baseline)
            }
        } else {
            idle_duration_ms
        };

        match self.tracker.update(effective_idle_ms) {
            Some(IdleTransition::EnteredIdle) => {
                if blocked || self.dimmed {
                    return IdleDimmingAction::None;
                }
                let target = idle_brightness.min(100);
                self.saved_brightness.clear();
                let mut to_dim = Vec::new();
                for (id, level) in current_monitors {
                    let cur = (*level).min(100);
                    if cur > target {
                        self.saved_brightness.insert(id.clone(), cur);
                        to_dim.push((id.clone(), target));
                    }
                }
                if to_dim.is_empty() {
                    return IdleDimmingAction::None;
                }
                self.dimmed = true;
                self.blocked_baseline_ms = None;
                IdleDimmingAction::DimMonitors(to_dim)
            }
            Some(IdleTransition::ExitedIdle) => {
                if !self.dimmed {
                    return IdleDimmingAction::None;
                }
                self.dimmed = false;
                self.blocked_baseline_ms = None;
                let restore: Vec<(String, u8)> = std::mem::take(&mut self.saved_brightness)
                    .into_iter()
                    .collect();
                IdleDimmingAction::Restore(restore)
            }
            None => IdleDimmingAction::None,
        }
    }
}

/// Platform-independent condvar polling worker used by `MediaPlaybackMonitor`.
#[cfg(any(windows, test))]
struct MediaPollWorker {
    playing: std::sync::Arc<std::sync::atomic::AtomicBool>,
    stop: std::sync::Arc<(std::sync::Mutex<bool>, std::sync::Condvar)>,
    handle: Option<std::thread::JoinHandle<()>>,
}

#[cfg(any(windows, test))]
impl MediaPollWorker {
    fn run_poll_loop<F>(
        interval: std::time::Duration,
        playing: &std::sync::atomic::AtomicBool,
        stop: &(std::sync::Mutex<bool>, std::sync::Condvar),
        mut probe: F,
    ) where
        F: FnMut() -> bool,
    {
        use std::sync::atomic::Ordering;

        let (lock, cv) = stop;
        loop {
            {
                let Ok(stopped) = lock.lock() else {
                    break;
                };
                if *stopped {
                    break;
                }
            }

            let active = probe();
            playing.store(active, Ordering::Relaxed);

            let Ok(guard) = lock.lock() else {
                break;
            };
            if *guard {
                break;
            }
            let Ok((guard, _)) = cv.wait_timeout(guard, interval) else {
                break;
            };
            if *guard {
                break;
            }
        }
    }

    #[cfg(test)]
    fn start_with_probe<F>(interval: std::time::Duration, probe: F) -> Self
    where
        F: FnMut() -> bool + Send + 'static,
    {
        Self::start_with_runner(move |playing, stop| {
            Self::run_poll_loop(interval, playing, stop, probe);
        })
    }

    fn start_with_runner<R>(runner: R) -> Self
    where
        R: FnOnce(&std::sync::atomic::AtomicBool, &(std::sync::Mutex<bool>, std::sync::Condvar))
            + Send
            + 'static,
    {
        use std::sync::atomic::AtomicBool;
        use std::sync::{Arc, Condvar, Mutex};

        let playing = Arc::new(AtomicBool::new(false));
        let stop = Arc::new((Mutex::new(false), Condvar::new()));
        let playing_bg = Arc::clone(&playing);
        let stop_bg = Arc::clone(&stop);

        let handle = std::thread::Builder::new()
            .name("tt-media-poller".into())
            .spawn(move || {
                runner(&playing_bg, &stop_bg);
            })
            .ok();

        Self {
            playing,
            stop,
            handle,
        }
    }

    fn is_media_playing(&self) -> bool {
        self.playing.load(std::sync::atomic::Ordering::Relaxed)
    }

    fn signal_stop(&self) {
        let (lock, cv) = &*self.stop;
        if let Ok(mut stopped) = lock.lock() {
            *stopped = true;
            cv.notify_all();
        }
    }

    fn stop_and_join(&mut self) {
        self.signal_stop();
        if let Some(handle) = self.handle.take() {
            let _ = handle.join();
        }
    }
}

#[cfg(any(windows, test))]
impl Drop for MediaPollWorker {
    fn drop(&mut self) {
        self.signal_stop();
        // Intentionally do not join on Drop so UI-thread teardown never blocks.
    }
}

/// Pure helper classifying `QUERY_USER_NOTIFICATION_STATE` integer values as fullscreen/busy.
/// Matches `QUNS_BUSY` (2), `QUNS_RUNNING_D3D_FULL_SCREEN` (3), and `QUNS_PRESENTATION_MODE` (4).
pub const fn is_fullscreen_notification_state(state: i32) -> bool {
    matches!(state, 2..=4)
}

#[cfg(windows)]
mod win32 {
    use super::*;
    use std::ffi::c_void;
    use std::mem::size_of;
    use windows::core::{Error, GUID};
    use windows::Win32::Foundation::{HANDLE, HWND};
    use windows::Win32::System::Power::{
        GetSystemPowerStatus, RegisterPowerSettingNotification, UnregisterPowerSettingNotification,
        HPOWERNOTIFY, POWERBROADCAST_SETTING, SYSTEM_POWER_STATUS,
    };
    use windows::Win32::System::RemoteDesktop::{
        WTSRegisterSessionNotification, WTSUnRegisterSessionNotification, NOTIFY_FOR_THIS_SESSION,
    };
    use windows::Win32::System::SystemInformation::GetTickCount64;
    use windows::Win32::UI::Input::KeyboardAndMouse::{GetLastInputInfo, LASTINPUTINFO};
    use windows::Win32::UI::WindowsAndMessaging::{
        RegisterDeviceNotificationW, UnregisterDeviceNotification, DBT_DEVICEARRIVAL,
        DBT_DEVICEREMOVECOMPLETE, DBT_DEVTYP_DEVICEINTERFACE, DEVICE_NOTIFY_WINDOW_HANDLE,
        DEV_BROADCAST_DEVICEINTERFACE_W, DEV_BROADCAST_HDR, HDEVNOTIFY, PBT_APMPOWERSTATUSCHANGE,
        PBT_APMRESUMEAUTOMATIC, PBT_APMRESUMESUSPEND, PBT_APMSUSPEND, PBT_POWERSETTINGCHANGE,
        WTS_CONSOLE_CONNECT, WTS_CONSOLE_DISCONNECT, WTS_REMOTE_CONNECT, WTS_REMOTE_DISCONNECT,
        WTS_SESSION_LOCK, WTS_SESSION_UNLOCK,
    };

    // Standard Windows power setting and device interface GUIDs (from winnt.h / poclass.h / ntddvdeo.h)
    const GUID_LIDSWITCH_STATE_CHANGE: GUID =
        GUID::from_u128(0xBA3E0F4D_B817_4094_A2D1_D56379E6A0F3);
    const GUID_CONSOLE_DISPLAY_STATE: GUID =
        GUID::from_u128(0x6FE69556_704A_47A0_8F24_C28D936FDA47);
    const GUID_ACDC_POWER_SOURCE: GUID = GUID::from_u128(0x5D3E9A59_E9D5_4B00_A6BD_FF34FF516548);
    const GUID_VIDEO_CURRENT_MONITOR_BRIGHTNESS: GUID =
        GUID::from_u128(0xADED5E82_B909_4619_9949_F5D71DAC0BCB);
    const GUID_DEVINTERFACE_MONITOR: GUID = GUID::from_u128(0xE6F07B5F_EE97_4A90_B076_33F57BF4EAA7);

    /// RAII guard for Win32 `RegisterPowerSettingNotification` handles.
    pub struct PowerNotificationGuard {
        handles: Vec<HPOWERNOTIFY>,
    }

    impl PowerNotificationGuard {
        /// Register lid-switch, console display state, AC/DC power source, and
        /// current monitor brightness notifications for `hwnd`.
        pub fn register(hwnd: HWND) -> Result<Self, Error> {
            let mut handles = Vec::with_capacity(4);
            for guid in [
                GUID_LIDSWITCH_STATE_CHANGE,
                GUID_CONSOLE_DISPLAY_STATE,
                GUID_ACDC_POWER_SOURCE,
                GUID_VIDEO_CURRENT_MONITOR_BRIGHTNESS,
            ] {
                let handle = unsafe {
                    RegisterPowerSettingNotification(hwnd, &guid, DEVICE_NOTIFY_WINDOW_HANDLE)?
                };
                handles.push(handle);
            }
            Ok(Self { handles })
        }
    }

    impl Drop for PowerNotificationGuard {
        fn drop(&mut self) {
            for handle in self.handles.drain(..) {
                unsafe {
                    let _ = UnregisterPowerSettingNotification(handle);
                }
            }
        }
    }

    /// RAII guard for Win32 `WTSRegisterSessionNotification` (`WM_WTSSESSION_CHANGE`).
    pub struct SessionNotificationGuard {
        hwnd: HWND,
    }

    impl SessionNotificationGuard {
        /// Register `hwnd` for session lock/unlock and console/RDP connect/disconnect events.
        pub fn register(hwnd: HWND) -> Result<Self, Error> {
            unsafe {
                WTSRegisterSessionNotification(hwnd, NOTIFY_FOR_THIS_SESSION)?;
            }
            Ok(Self { hwnd })
        }
    }

    impl Drop for SessionNotificationGuard {
        fn drop(&mut self) {
            unsafe {
                let _ = WTSUnRegisterSessionNotification(self.hwnd);
            }
        }
    }

    /// Decode a `WM_WTSSESSION_CHANGE` message into a [`SessionEvent`].
    pub fn decode_session_change(wparam: usize) -> Option<SessionEvent> {
        match wparam as u32 {
            WTS_SESSION_LOCK => Some(SessionEvent::Locked),
            WTS_SESSION_UNLOCK => Some(SessionEvent::Unlocked),
            WTS_CONSOLE_CONNECT => Some(SessionEvent::ConsoleConnected),
            WTS_CONSOLE_DISCONNECT => Some(SessionEvent::ConsoleDisconnected),
            WTS_REMOTE_CONNECT => Some(SessionEvent::RemoteConnected),
            WTS_REMOTE_DISCONNECT => Some(SessionEvent::RemoteDisconnected),
            _ => None,
        }
    }

    /// RAII guard for Win32 `RegisterDeviceNotificationW` (`WM_DEVICECHANGE` for `GUID_DEVINTERFACE_MONITOR`).
    pub struct DeviceNotificationGuard {
        handle: HDEVNOTIFY,
    }

    impl DeviceNotificationGuard {
        /// Register `hwnd` for monitor device interface arrival and removal notifications.
        pub fn register_monitor_interface(hwnd: HWND) -> Result<Self, Error> {
            let filter = DEV_BROADCAST_DEVICEINTERFACE_W {
                dbcc_size: size_of::<DEV_BROADCAST_DEVICEINTERFACE_W>() as u32,
                dbcc_devicetype: DBT_DEVTYP_DEVICEINTERFACE.0,
                dbcc_reserved: 0,
                dbcc_classguid: GUID_DEVINTERFACE_MONITOR,
                dbcc_name: [0],
            };
            let handle = unsafe {
                RegisterDeviceNotificationW(
                    HANDLE(hwnd.0),
                    (&filter as *const DEV_BROADCAST_DEVICEINTERFACE_W).cast::<c_void>(),
                    DEVICE_NOTIFY_WINDOW_HANDLE,
                )?
            };
            Ok(Self { handle })
        }
    }

    impl Drop for DeviceNotificationGuard {
        fn drop(&mut self) {
            unsafe {
                let _ = UnregisterDeviceNotification(self.handle);
            }
        }
    }

    /// Decode a `WM_DEVICECHANGE` message for `GUID_DEVINTERFACE_MONITOR` into a [`DeviceEvent`].
    pub fn decode_device_change(wparam: usize, lparam: isize) -> Option<DeviceEvent> {
        let ev = match wparam as u32 {
            DBT_DEVICEARRIVAL => DeviceEvent::MonitorArrived,
            DBT_DEVICEREMOVECOMPLETE => DeviceEvent::MonitorRemoved,
            _ => return None,
        };
        if lparam == 0 {
            return None;
        }
        unsafe {
            let hdr = &*(lparam as *const DEV_BROADCAST_HDR);
            if hdr.dbch_devicetype != DBT_DEVTYP_DEVICEINTERFACE
                || (hdr.dbch_size as usize) < size_of::<DEV_BROADCAST_DEVICEINTERFACE_W>()
            {
                return None;
            }
            let dev = &*(lparam as *const DEV_BROADCAST_DEVICEINTERFACE_W);
            if dev.dbcc_classguid == GUID_DEVINTERFACE_MONITOR {
                Some(ev)
            } else {
                None
            }
        }
    }

    /// Queries current AC/battery power status via Win32 `GetSystemPowerStatus`.
    pub fn query_power_status() -> Option<PowerStatus> {
        let mut status = SYSTEM_POWER_STATUS::default();
        unsafe {
            GetSystemPowerStatus(&mut status).ok()?;
        }
        let source = match status.ACLineStatus {
            0 => PowerSource::Battery,
            1 => PowerSource::Ac,
            _ => PowerSource::Unknown,
        };
        let battery_percent = if status.BatteryLifePercent <= 100 {
            Some(status.BatteryLifePercent)
        } else {
            None
        };
        let battery_saver = (status.SystemStatusFlag & 1) != 0;
        Some(PowerStatus {
            source,
            battery_percent,
            battery_saver,
        })
    }

    /// Decode a `WM_POWERBROADCAST` message into a [`PowerEvent`].
    pub fn decode_power_broadcast(wparam: usize, lparam: isize) -> Option<PowerEvent> {
        match wparam as u32 {
            PBT_APMSUSPEND => Some(PowerEvent::Suspend),
            PBT_APMRESUMEAUTOMATIC => Some(PowerEvent::ResumeAutomatic),
            PBT_APMRESUMESUSPEND => Some(PowerEvent::ResumeSuspend),
            PBT_APMPOWERSTATUSCHANGE => {
                query_power_status().map(|st| PowerEvent::PowerSourceChanged(st.source))
            }
            PBT_POWERSETTINGCHANGE if lparam != 0 => unsafe {
                let setting = &*(lparam as *const POWERBROADCAST_SETTING);
                if setting.DataLength < 4 {
                    return None;
                }
                let data = u32::from_le_bytes([
                    setting.Data[0],
                    setting.Data.get(1).copied().unwrap_or(0),
                    setting.Data.get(2).copied().unwrap_or(0),
                    setting.Data.get(3).copied().unwrap_or(0),
                ]);
                if setting.PowerSetting == GUID_LIDSWITCH_STATE_CHANGE {
                    let state = match data {
                        0 => LidState::Closed,
                        1 => LidState::Open,
                        _ => LidState::Unknown,
                    };
                    Some(PowerEvent::LidStateChanged(state))
                } else if setting.PowerSetting == GUID_CONSOLE_DISPLAY_STATE {
                    let state = match data {
                        0 => DisplayState::Off,
                        1 => DisplayState::On,
                        2 => DisplayState::Dimmed,
                        _ => DisplayState::Unknown,
                    };
                    Some(PowerEvent::DisplayStateChanged(state))
                } else if setting.PowerSetting == GUID_ACDC_POWER_SOURCE {
                    Some(PowerEvent::PowerSourceChanged(decode_acdc_power_source(
                        data,
                    )))
                } else if setting.PowerSetting == GUID_VIDEO_CURRENT_MONITOR_BRIGHTNESS {
                    Some(PowerEvent::ExternalBrightnessChanged(
                        decode_external_brightness(data),
                    ))
                } else {
                    None
                }
            },
            _ => None,
        }
    }

    /// Query elapsed milliseconds since the last keyboard/mouse input.
    pub fn query_idle_duration_ms() -> Option<u32> {
        unsafe {
            let mut info = LASTINPUTINFO {
                cbSize: std::mem::size_of::<LASTINPUTINFO>() as u32,
                dwTime: 0,
            };
            if GetLastInputInfo(&mut info).as_bool() {
                let now = GetTickCount64() as u32;
                Some(now.wrapping_sub(info.dwTime))
            } else {
                None
            }
        }
    }

    /// Queries Windows `SHQueryUserNotificationState` to detect fullscreen apps,
    /// exclusive D3D games, or presentation mode. Falls back safely to `false` on error.
    pub fn query_fullscreen_active() -> bool {
        use windows::Win32::UI::Shell::SHQueryUserNotificationState;
        unsafe {
            match SHQueryUserNotificationState() {
                Ok(state) => is_fullscreen_notification_state(state.0),
                Err(_) => false,
            }
        }
    }

    /// Queries Windows Sensor API for a GPS/location sensor reading `(latitude, longitude)`.
    /// Returns `None` if location services are unavailable, disabled, or denied.
    pub fn query_windows_location() -> Option<(f64, f64)> {
        use windows::Win32::Devices::Sensors::{
            ISensorManager, SensorManager, SENSOR_CATEGORY_LOCATION,
            SENSOR_DATA_TYPE_LATITUDE_DEGREES, SENSOR_DATA_TYPE_LONGITUDE_DEGREES,
        };
        use windows::Win32::System::Com::{
            CoCreateInstance, CoInitializeEx, CoUninitialize, CLSCTX_INPROC_SERVER,
            COINIT_APARTMENTTHREADED,
        };
        use windows::Win32::System::Variant::{VT_R4, VT_R8};

        unsafe {
            let hr = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
            let should_uninit = hr.is_ok();
            let result = (|| -> Option<(f64, f64)> {
                let manager: ISensorManager =
                    CoCreateInstance(&SensorManager, None, CLSCTX_INPROC_SERVER).ok()?;
                let collection = manager
                    .GetSensorsByCategory(&SENSOR_CATEGORY_LOCATION)
                    .ok()?;
                let count = collection.GetCount().ok()?;
                for idx in 0..count {
                    let Ok(sensor) = collection.GetAt(idx) else {
                        continue;
                    };
                    let Ok(report) = sensor.GetData() else {
                        continue;
                    };
                    let Ok(lat_pv) = report.GetSensorValue(&SENSOR_DATA_TYPE_LATITUDE_DEGREES)
                    else {
                        continue;
                    };
                    let Ok(lon_pv) = report.GetSensorValue(&SENSOR_DATA_TYPE_LONGITUDE_DEGREES)
                    else {
                        continue;
                    };
                    let extract_f64 = |pv: &windows::core::PROPVARIANT| -> Option<f64> {
                        let raw = &pv.as_raw().Anonymous.Anonymous;
                        if raw.vt == VT_R8.0 {
                            Some(raw.Anonymous.dblVal)
                        } else if raw.vt == VT_R4.0 {
                            Some(f64::from(raw.Anonymous.fltVal))
                        } else {
                            None
                        }
                    };
                    if let (Some(lat), Some(lon)) = (extract_f64(&lat_pv), extract_f64(&lon_pv))
                        && lat.is_finite()
                        && lon.is_finite()
                        && (-90.0..=90.0).contains(&lat)
                        && (-180.0..=180.0).contains(&lon)
                    {
                        return Some((lat, lon));
                    }
                }
                None
            })();
            if should_uninit {
                CoUninitialize();
            }
            result
        }
    }

    /// Stateful WASAPI audio-session probe caching `IMMDeviceEnumerator`, the default
    /// render endpoint ID, and `IAudioSessionManager2` on the dedicated MTA thread.
    /// Must be dropped before `CoUninitialize()` runs.
    struct WasapiAudioSessionProbe {
        enumerator: Option<windows::Win32::Media::Audio::IMMDeviceEnumerator>,
        endpoint_id: Option<String>,
        session_manager: Option<windows::Win32::Media::Audio::IAudioSessionManager2>,
    }

    impl WasapiAudioSessionProbe {
        fn new() -> Self {
            Self {
                enumerator: None,
                endpoint_id: None,
                session_manager: None,
            }
        }

        fn invalidate_endpoint(&mut self) {
            self.session_manager = None;
            self.endpoint_id = None;
        }

        fn invalidate_all(&mut self) {
            self.invalidate_endpoint();
            self.enumerator = None;
        }

        unsafe fn read_endpoint_id(
            device: &windows::Win32::Media::Audio::IMMDevice,
        ) -> windows::core::Result<String> {
            use windows::Win32::System::Com::CoTaskMemFree;

            let raw_id = unsafe { device.GetId()? };
            let id = unsafe { raw_id.to_string() }.unwrap_or_default();
            unsafe {
                CoTaskMemFree(Some(raw_id.0.cast()));
            }
            Ok(id)
        }

        unsafe fn try_query_once(&mut self) -> windows::core::Result<bool> {
            use windows::Win32::Media::Audio::{
                eMultimedia, eRender, AudioSessionStateActive, IAudioSessionManager2,
                IMMDeviceEnumerator, MMDeviceEnumerator,
            };
            use windows::Win32::System::Com::{CoCreateInstance, CLSCTX_ALL};

            if self.enumerator.is_none() {
                let enumerator: IMMDeviceEnumerator =
                    unsafe { CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL)? };
                self.enumerator = Some(enumerator);
            }
            let enumerator = self.enumerator.as_ref().expect("enumerator initialized");
            let device = unsafe { enumerator.GetDefaultAudioEndpoint(eRender, eMultimedia)? };
            let current_id = unsafe { Self::read_endpoint_id(&device)? };

            if self.session_manager.is_none()
                || self.endpoint_id.as_deref() != Some(current_id.as_str())
            {
                let manager: IAudioSessionManager2 = unsafe { device.Activate(CLSCTX_ALL, None)? };
                self.endpoint_id = Some(current_id);
                self.session_manager = Some(manager);
            }

            let manager = self
                .session_manager
                .as_ref()
                .expect("session manager initialized");
            let session_enum = unsafe { manager.GetSessionEnumerator()? };
            let count = unsafe { session_enum.GetCount()? };
            for i in 0..count {
                if let Ok(session) = unsafe { session_enum.GetSession(i) }
                    && let Ok(state) = unsafe { session.GetState() }
                    && state == AudioSessionStateActive
                {
                    return Ok(true);
                }
            }
            Ok(false)
        }

        /// Queries whether any audio session on the default multimedia render endpoint
        /// is currently active, recovering once on endpoint change or COM/RPC error.
        unsafe fn query_active(&mut self) -> bool {
            if let Ok(active) = unsafe { self.try_query_once() } {
                return active;
            }
            self.invalidate_all();
            unsafe { self.try_query_once() }.unwrap_or(false)
        }
    }

    /// Non-blocking background poller caching whether Windows reports active media playback.
    /// Safe to query from the Win32 UI message loop without stalling.
    pub struct MediaPlaybackMonitor {
        worker: MediaPollWorker,
    }

    impl MediaPlaybackMonitor {
        pub fn start() -> Self {
            use std::time::Duration;
            use windows::Win32::System::Com::{
                CoInitializeEx, CoUninitialize, COINIT_MULTITHREADED,
            };

            let worker = MediaPollWorker::start_with_runner(|playing, stop| unsafe {
                let hr = CoInitializeEx(None, COINIT_MULTITHREADED);
                let should_uninit = hr.is_ok();
                {
                    let mut probe = WasapiAudioSessionProbe::new();
                    MediaPollWorker::run_poll_loop(Duration::from_secs(2), playing, stop, || {
                        probe.query_active()
                    });
                    // `probe` and all cached COM interfaces drop here before CoUninitialize().
                }
                if should_uninit {
                    CoUninitialize();
                }
            });

            Self { worker }
        }

        pub fn is_media_playing(&self) -> bool {
            self.worker.is_media_playing()
        }

        /// Signals the poller to exit and joins the background thread synchronously.
        pub fn stop_and_join(&mut self) {
            self.worker.stop_and_join();
        }
    }
}

#[cfg(windows)]
pub use win32::{
    decode_device_change, decode_power_broadcast, decode_session_change, query_fullscreen_active,
    query_idle_duration_ms, query_power_status, query_windows_location, DeviceNotificationGuard,
    MediaPlaybackMonitor, PowerNotificationGuard, SessionNotificationGuard,
};

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn idle_tracker_emits_transitions() {
        let mut tracker = IdleTracker::new(60_000);
        assert_eq!(tracker.update(30_000), None);
        assert!(!tracker.is_idle());
        assert_eq!(tracker.update(60_000), Some(IdleTransition::EnteredIdle));
        assert!(tracker.is_idle());
        assert_eq!(tracker.update(90_000), None);
        assert_eq!(tracker.update(1_000), Some(IdleTransition::ExitedIdle));
        assert!(!tracker.is_idle());
    }

    #[test]
    fn modern_standby_display_off_and_on_pauses_resumes_and_arms_wake_catchup() {
        let mut state = LifecycleState::new();
        assert!(!state.is_automation_paused(true));

        // Display turns off (Modern Standby entry): pause automation, cancel transitions.
        let off = state.handle_event(
            LifecycleEvent::Power(PowerEvent::DisplayStateChanged(DisplayState::Off)),
            true,
            true,
        );
        assert!(state.is_display_off());
        assert!(state.is_automation_paused(true));
        assert!(off.sync_automation_timer);
        assert!(off.cancel_transitions);
        assert!(!off.trigger_refresh);

        // Display wakes (Modern Standby exit): resume, trigger refresh, schedule retries, arm catch-up.
        let on = state.handle_event(
            LifecycleEvent::Power(PowerEvent::DisplayStateChanged(DisplayState::On)),
            true,
            true,
        );
        assert!(!state.is_display_off());
        assert!(!state.is_automation_paused(true));
        assert!(on.sync_automation_timer);
        assert!(on.trigger_refresh);
        assert!(on.arm_wake_catchup);
        assert_eq!(on.schedule_wake_retry_ms, Some(WAKE_RETRY_DELAYS_MS[0]));
        assert!(state.has_pending_wake_retries());

        // Repeated DisplayStateChanged(On) does not duplicate retry scheduling.
        let dup = state.handle_event(
            LifecycleEvent::Power(PowerEvent::DisplayStateChanged(DisplayState::On)),
            true,
            true,
        );
        assert_eq!(dup.schedule_wake_retry_ms, None);
        assert!(!dup.trigger_refresh);
    }

    #[test]
    fn wake_retry_sequence_advances_and_cancels_on_suspend_or_lock() {
        let mut state = LifecycleState::new();
        let resume = state.handle_event(
            LifecycleEvent::Power(PowerEvent::ResumeAutomatic),
            true,
            true,
        );
        assert_eq!(resume.schedule_wake_retry_ms, Some(WAKE_RETRY_DELAYS_MS[0]));
        assert!(resume.arm_wake_catchup);

        // Subsequent ResumeSuspend coalesces into the active retry schedule.
        let resume2 =
            state.handle_event(LifecycleEvent::Power(PowerEvent::ResumeSuspend), true, true);
        assert_eq!(resume2.schedule_wake_retry_ms, None);

        // Advance through all retry steps.
        let (r1, next1) = state.on_wake_retry_timer();
        assert!(r1);
        assert_eq!(next1, Some(WAKE_RETRY_DELAYS_MS[1]));

        let (r2, next2) = state.on_wake_retry_timer();
        assert!(r2);
        assert_eq!(next2, Some(WAKE_RETRY_DELAYS_MS[2]));

        let (r3, next3) = state.on_wake_retry_timer();
        assert!(r3);
        assert_eq!(next3, None);
        assert!(!state.has_pending_wake_retries());

        // Schedule again via hotplug, then cancel immediately on Suspend.
        let plug = state.handle_event(
            LifecycleEvent::Device(DeviceEvent::MonitorArrived),
            true,
            false,
        );
        assert!(plug.trigger_refresh);
        assert_eq!(plug.schedule_wake_retry_ms, Some(WAKE_RETRY_DELAYS_MS[0]));

        let suspend = state.handle_event(LifecycleEvent::Power(PowerEvent::Suspend), true, false);
        assert!(suspend.cancel_wake_retries);
        assert!(suspend.cancel_transitions);
        assert!(!state.has_pending_wake_retries());
        assert_eq!(state.on_wake_retry_timer(), (false, None));
    }

    #[test]
    fn session_lock_and_rdp_respect_disable_on_lock_screen_setting() {
        let mut state = LifecycleState::new();

        // With disable_on_lock_screen = true, locking pauses automation and suppresses hotkeys.
        let locked = state.handle_event(LifecycleEvent::Session(SessionEvent::Locked), true, false);
        assert!(state.is_session_locked());
        assert!(state.is_automation_paused(true));
        assert!(state.is_hotkey_suppressed(true));
        assert!(locked.sync_automation_timer);
        assert!(locked.cancel_transitions);

        // With disable_on_lock_screen = false, lock screen does NOT pause automation or hotkeys.
        assert!(!state.is_automation_paused(false));
        assert!(!state.is_hotkey_suppressed(false));

        // Unlocking clears lock state, restores automation, and schedules debounced refresh.
        let unlocked =
            state.handle_event(LifecycleEvent::Session(SessionEvent::Unlocked), true, false);
        assert!(!state.is_session_locked());
        assert!(!state.is_automation_paused(true));
        assert!(unlocked.sync_automation_timer);
        assert!(unlocked.trigger_refresh);
        assert_eq!(
            unlocked.schedule_wake_retry_ms,
            Some(WAKE_RETRY_DELAYS_MS[0])
        );

        // RDP disconnect always pauses automation and cancels retries; reconnect restores.
        let disc = state.handle_event(
            LifecycleEvent::Session(SessionEvent::RemoteDisconnected),
            false,
            false,
        );
        assert!(state.is_session_disconnected());
        assert!(state.is_automation_paused(false));
        assert!(disc.cancel_transitions);
        assert!(disc.cancel_wake_retries);

        let conn = state.handle_event(
            LifecycleEvent::Session(SessionEvent::RemoteConnected),
            false,
            false,
        );
        assert!(!state.is_session_disconnected());
        assert!(!state.is_automation_paused(false));
        assert!(conn.sync_automation_timer);
        assert!(conn.trigger_refresh);
        assert_eq!(conn.schedule_wake_retry_ms, Some(WAKE_RETRY_DELAYS_MS[0]));
    }

    #[test]
    fn device_hotplug_and_display_change_share_single_retry_schedule() {
        let mut state = LifecycleState::new();
        let dev = state.handle_event(
            LifecycleEvent::Device(DeviceEvent::MonitorArrived),
            true,
            false,
        );
        assert!(dev.trigger_refresh);
        assert_eq!(dev.schedule_wake_retry_ms, Some(WAKE_RETRY_DELAYS_MS[0]));

        // Burst WM_DISPLAYCHANGE immediately after WM_DEVICECHANGE reuses the active retry schedule.
        let disp = state.handle_event(LifecycleEvent::DisplayChange, true, false);
        assert!(disp.trigger_refresh);
        assert_eq!(disp.schedule_wake_retry_ms, None);
    }

    #[test]
    fn idle_dimming_controller_dims_captures_snapshot_and_restores_on_input() {
        let mut ctrl = IdleDimmingController::new();
        let monitors = vec![("m1".to_string(), 80), ("m2".to_string(), 55)];

        // Below 5-minute threshold -> no action
        assert_eq!(
            ctrl.poll(299_000, true, 5, false, &monitors, 10),
            IdleDimmingAction::None
        );
        assert!(!ctrl.is_dimmed());

        // Crosses 5-minute threshold -> dims and snapshots pre-idle levels
        assert_eq!(
            ctrl.poll(300_000, true, 5, false, &monitors, 10),
            IdleDimmingAction::DimMonitors(vec![("m1".to_string(), 10), ("m2".to_string(), 10)])
        );
        assert!(ctrl.is_dimmed());
        assert_eq!(ctrl.saved_snapshot().get("m1"), Some(&80));
        assert_eq!(ctrl.saved_snapshot().get("m2"), Some(&55));

        // Staying idle -> no repeat action
        assert_eq!(
            ctrl.poll(360_000, true, 5, false, &monitors, 10),
            IdleDimmingAction::None
        );

        // User moves mouse (idle resets to 200ms) -> restores snapshot
        assert_eq!(
            ctrl.poll(200, true, 5, false, &monitors, 10),
            IdleDimmingAction::Restore(vec![("m1".to_string(), 80), ("m2".to_string(), 55)])
        );
        assert!(!ctrl.is_dimmed());
        assert!(ctrl.saved_snapshot().is_empty());
    }

    #[test]
    fn idle_dimming_controller_blocks_when_fullscreen_or_media_active() {
        let mut ctrl = IdleDimmingController::new();
        let monitors = vec![("m1".to_string(), 70)];

        // Exceeds timeout, but blocked by fullscreen or media -> records 900_000ms baseline
        assert_eq!(
            ctrl.poll(900_000, true, 5, true, &monitors, 15),
            IdleDimmingAction::None
        );
        assert!(!ctrl.is_dimmed());

        // Immediately after unblocking (only 5s elapsed since baseline), must NOT dim yet
        assert_eq!(
            ctrl.poll(905_000, true, 5, false, &monitors, 15),
            IdleDimmingAction::None
        );
        assert!(!ctrl.is_dimmed());

        // Just before full 5-minute post-block window -> still not dimmed
        assert_eq!(
            ctrl.poll(1_199_999, true, 5, false, &monitors, 15),
            IdleDimmingAction::None
        );
        assert!(!ctrl.is_dimmed());

        // Full 5-minute window elapsed after unblocking -> enters idle and dims
        assert_eq!(
            ctrl.poll(1_200_000, true, 5, false, &monitors, 15),
            IdleDimmingAction::DimMonitors(vec![("m1".to_string(), 15)])
        );
        assert!(ctrl.is_dimmed());
    }

    #[test]
    fn idle_dimming_controller_new_user_input_clears_media_block_baseline() {
        let mut ctrl = IdleDimmingController::new();
        let monitors = vec![("m1".to_string(), 75)];

        // Blocked at 900_000ms
        assert_eq!(
            ctrl.poll(900_000, true, 5, true, &monitors, 10),
            IdleDimmingAction::None
        );

        // Unblocked, then user moves mouse so idle_duration_ms drops to 500ms -> clears baseline
        assert_eq!(
            ctrl.poll(500, true, 5, false, &monitors, 10),
            IdleDimmingAction::None
        );
        assert_eq!(
            ctrl.poll(299_000, true, 5, false, &monitors, 10),
            IdleDimmingAction::None
        );
        assert_eq!(
            ctrl.poll(300_000, true, 5, false, &monitors, 10),
            IdleDimmingAction::DimMonitors(vec![("m1".to_string(), 10)])
        );
        assert!(ctrl.is_dimmed());
    }

    #[test]
    fn idle_dimming_controller_skips_monitors_already_at_or_below_idle_brightness() {
        let mut ctrl = IdleDimmingController::new();
        let mixed = vec![
            ("bright".to_string(), 60),
            ("equal".to_string(), 10),
            ("dim".to_string(), 5),
        ];

        assert_eq!(
            ctrl.poll(300_000, true, 5, false, &mixed, 10),
            IdleDimmingAction::DimMonitors(vec![("bright".to_string(), 10)])
        );
        assert!(ctrl.is_dimmed());
        assert_eq!(ctrl.saved_snapshot().len(), 1);
        assert_eq!(ctrl.saved_snapshot().get("bright"), Some(&60));
        assert!(!ctrl.saved_snapshot().contains_key("equal"));
        assert!(!ctrl.saved_snapshot().contains_key("dim"));

        // When all monitors are already <= idle_brightness, stay undimmed and return None
        let mut ctrl2 = IdleDimmingController::new();
        let all_dim = vec![("m1".to_string(), 5), ("m2".to_string(), 10)];
        assert_eq!(
            ctrl2.poll(300_000, true, 5, false, &all_dim, 10),
            IdleDimmingAction::None
        );
        assert!(!ctrl2.is_dimmed());
        assert!(ctrl2.saved_snapshot().is_empty());
    }

    #[test]
    fn idle_dimming_controller_reset_and_take_restore_snapshot() {
        let mut ctrl = IdleDimmingController::new();
        let monitors = vec![("m1".to_string(), 80)];

        assert_eq!(
            ctrl.poll(300_000, true, 5, false, &monitors, 10),
            IdleDimmingAction::DimMonitors(vec![("m1".to_string(), 10)])
        );
        assert!(ctrl.is_dimmed());

        // Reset clears dimmed state and prevents stale Restore on subsequent poll
        ctrl.reset();
        assert!(!ctrl.is_dimmed());
        assert!(ctrl.saved_snapshot().is_empty());
        assert_eq!(
            ctrl.poll(100, true, 5, false, &monitors, 10),
            IdleDimmingAction::None
        );

        // Dim again and take restore snapshot once for graceful shutdown
        assert_eq!(
            ctrl.poll(300_000, true, 5, false, &monitors, 10),
            IdleDimmingAction::DimMonitors(vec![("m1".to_string(), 10)])
        );
        assert_eq!(ctrl.take_restore_snapshot(), vec![("m1".to_string(), 80)]);
        assert!(!ctrl.is_dimmed());
        assert!(ctrl.take_restore_snapshot().is_empty());
    }

    #[test]
    fn lifecycle_sets_reset_idle_dimming_on_pause_events() {
        let mut state = LifecycleState::new();
        assert!(
            state
                .handle_event(LifecycleEvent::Power(PowerEvent::Suspend), true, true)
                .reset_idle_dimming
        );

        let mut state = LifecycleState::new();
        assert!(
            state
                .handle_event(
                    LifecycleEvent::Power(PowerEvent::DisplayStateChanged(DisplayState::Off)),
                    true,
                    true,
                )
                .reset_idle_dimming
        );

        let mut state = LifecycleState::new();
        assert!(
            state
                .handle_event(
                    LifecycleEvent::Session(SessionEvent::ConsoleDisconnected),
                    false,
                    true,
                )
                .reset_idle_dimming
        );

        let mut state = LifecycleState::new();
        assert!(
            state
                .handle_event(
                    LifecycleEvent::Session(SessionEvent::RemoteDisconnected),
                    false,
                    true,
                )
                .reset_idle_dimming
        );

        let mut state = LifecycleState::new();
        assert!(
            state
                .handle_event(LifecycleEvent::Session(SessionEvent::Locked), true, true)
                .reset_idle_dimming
        );

        let mut state = LifecycleState::new();
        assert!(
            !state
                .handle_event(LifecycleEvent::Session(SessionEvent::Locked), false, true)
                .reset_idle_dimming
        );
    }

    #[test]
    fn media_poll_worker_condvar_cadence_stop_and_non_blocking_drop() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        use std::sync::{mpsc, Arc};
        use std::time::{Duration, Instant};

        let calls = Arc::new(AtomicUsize::new(0));
        let calls_bg = Arc::clone(&calls);
        let (first_tx, first_rx) = mpsc::channel::<()>();
        let mut worker = MediaPollWorker::start_with_probe(Duration::from_secs(60), move || {
            let n = calls_bg.fetch_add(1, Ordering::SeqCst);
            if n == 0 {
                let _ = first_tx.send(());
            }
            true
        });

        first_rx
            .recv_timeout(Duration::from_secs(1))
            .expect("first probe should run promptly");
        // Wait briefly to confirm no intermediate 100ms wakeups trigger additional probes
        std::thread::sleep(Duration::from_millis(80));
        assert_eq!(calls.load(Ordering::SeqCst), 1);
        assert!(worker.is_media_playing());

        // stop_and_join wakes immediately despite 60s poll interval
        let t0 = Instant::now();
        worker.stop_and_join();
        assert!(t0.elapsed() < Duration::from_millis(500));

        // Dropping a worker with a slow in-flight probe does not block the caller
        let (started_tx, started_rx) = mpsc::channel::<()>();
        let (release_tx, release_rx) = mpsc::channel::<()>();
        let slow_worker = MediaPollWorker::start_with_probe(Duration::from_secs(60), move || {
            let _ = started_tx.send(());
            let _ = release_rx.recv_timeout(Duration::from_secs(2));
            false
        });
        started_rx
            .recv_timeout(Duration::from_secs(1))
            .expect("slow probe should start");
        let drop_t0 = Instant::now();
        drop(slow_worker);
        assert!(drop_t0.elapsed() < Duration::from_millis(100));
        let _ = release_tx.send(());
    }

    #[test]
    fn idle_dimming_controller_manual_adjustment_exits_cleanly_without_restoring_stale_snapshot() {
        let mut ctrl = IdleDimmingController::new();
        let monitors = vec![("m1".to_string(), 80)];

        assert_eq!(
            ctrl.poll(300_000, true, 5, false, &monitors, 10),
            IdleDimmingAction::DimMonitors(vec![("m1".to_string(), 10)])
        );
        assert!(ctrl.is_dimmed());

        // User manually drags slider while dimmed
        assert!(ctrl.on_manual_brightness_change());
        assert!(!ctrl.is_dimmed());
        assert!(ctrl.saved_snapshot().is_empty());

        // Subsequent poll on input does NOT emit stale Restore
        assert_eq!(
            ctrl.poll(100, true, 5, false, &monitors, 10),
            IdleDimmingAction::None
        );
    }

    #[test]
    fn idle_dimming_controller_disabling_while_dimmed_restores_previous_levels() {
        let mut ctrl = IdleDimmingController::new();
        let monitors = vec![("m1".to_string(), 65)];

        assert_eq!(
            ctrl.poll(300_000, true, 5, false, &monitors, 10),
            IdleDimmingAction::DimMonitors(vec![("m1".to_string(), 10)])
        );
        assert_eq!(
            ctrl.poll(305_000, false, 5, false, &monitors, 10),
            IdleDimmingAction::Restore(vec![("m1".to_string(), 65)])
        );
        assert!(!ctrl.is_dimmed());
    }

    #[test]
    fn fullscreen_notification_state_classification_matches_win32_quns() {
        assert!(!is_fullscreen_notification_state(1)); // QUNS_NOT_PRESENT
        assert!(is_fullscreen_notification_state(2)); // QUNS_BUSY
        assert!(is_fullscreen_notification_state(3)); // QUNS_RUNNING_D3D_FULL_SCREEN
        assert!(is_fullscreen_notification_state(4)); // QUNS_PRESENTATION_MODE
        assert!(!is_fullscreen_notification_state(5)); // QUNS_ACCEPTS_NOTIFICATIONS
        assert!(!is_fullscreen_notification_state(6)); // QUNS_QUIET_TIME
        assert!(!is_fullscreen_notification_state(7)); // QUNS_APP
    }

    #[test]
    fn decode_acdc_and_external_brightness_helpers_cover_bounds() {
        assert_eq!(decode_acdc_power_source(0), PowerSource::Ac);
        assert_eq!(decode_acdc_power_source(1), PowerSource::Battery);
        assert_eq!(decode_acdc_power_source(2), PowerSource::Battery);
        assert_eq!(decode_acdc_power_source(99), PowerSource::Unknown);

        assert_eq!(decode_external_brightness(0), 0);
        assert_eq!(decode_external_brightness(65), 65);
        assert_eq!(decode_external_brightness(100), 100);
        assert_eq!(decode_external_brightness(255), 100);
    }

    #[test]
    fn lifecycle_handles_power_source_transitions_and_respects_pause() {
        let mut state = LifecycleState::new();
        state.set_initial_power_source(PowerSource::Ac);
        assert_eq!(state.power_source(), PowerSource::Ac);

        // Duplicate AC notification is a no-op.
        let dup = state.handle_event(
            LifecycleEvent::Power(PowerEvent::PowerSourceChanged(PowerSource::Ac)),
            true,
            true,
        );
        assert_eq!(dup.apply_power_profile, None);
        assert!(!dup.trigger_refresh);

        // Transition AC -> Battery emits profile directive, refresh, and wake retries.
        let to_batt = state.handle_event(
            LifecycleEvent::Power(PowerEvent::PowerSourceChanged(PowerSource::Battery)),
            true,
            true,
        );
        assert_eq!(state.power_source(), PowerSource::Battery);
        assert_eq!(to_batt.apply_power_profile, Some(PowerSource::Battery));
        assert!(to_batt.trigger_refresh);
        assert_eq!(
            to_batt.schedule_wake_retry_ms,
            Some(WAKE_RETRY_DELAYS_MS[0])
        );

        // While suspended, power source state still updates but profile/refresh are suppressed.
        let _ = state.handle_event(LifecycleEvent::Power(PowerEvent::Suspend), true, true);
        let while_suspended = state.handle_event(
            LifecycleEvent::Power(PowerEvent::PowerSourceChanged(PowerSource::Ac)),
            true,
            true,
        );
        assert_eq!(state.power_source(), PowerSource::Ac);
        assert_eq!(while_suspended.apply_power_profile, None);
        assert!(!while_suspended.trigger_refresh);
    }

    #[test]
    fn lifecycle_arms_auto_apply_on_wake_display_on_unlock_display_change_and_arrival() {
        let mut state = LifecycleState::new();

        // Suspend -> Resume arms auto_apply.
        let _ = state.handle_event(LifecycleEvent::Power(PowerEvent::Suspend), true, false);
        let resume = state.handle_event(
            LifecycleEvent::Power(PowerEvent::ResumeAutomatic),
            true,
            false,
        );
        assert!(resume.arm_auto_apply);

        // Display Off -> Display On arms auto_apply.
        let _ = state.handle_event(
            LifecycleEvent::Power(PowerEvent::DisplayStateChanged(DisplayState::Off)),
            true,
            false,
        );
        let disp_on = state.handle_event(
            LifecycleEvent::Power(PowerEvent::DisplayStateChanged(DisplayState::On)),
            true,
            false,
        );
        assert!(disp_on.arm_auto_apply);

        // Lock -> Unlock arms auto_apply.
        let _ = state.handle_event(LifecycleEvent::Session(SessionEvent::Locked), true, false);
        let unlock =
            state.handle_event(LifecycleEvent::Session(SessionEvent::Unlocked), true, false);
        assert!(unlock.arm_auto_apply);

        // DisplayChange and MonitorArrived arm auto_apply; MonitorRemoved does not.
        let dc = state.handle_event(LifecycleEvent::DisplayChange, true, false);
        assert!(dc.arm_auto_apply);
        let arrived = state.handle_event(
            LifecycleEvent::Device(DeviceEvent::MonitorArrived),
            true,
            false,
        );
        assert!(arrived.arm_auto_apply);
        let removed = state.handle_event(
            LifecycleEvent::Device(DeviceEvent::MonitorRemoved),
            true,
            false,
        );
        assert!(!removed.arm_auto_apply);
    }
}
