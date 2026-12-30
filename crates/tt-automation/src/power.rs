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

/// System power source.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum PowerSource {
    Ac,
    Battery,
    #[default]
    Unknown,
}

/// High-level power/display events decoded from Win32 window messages.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PowerEvent {
    Suspend,
    ResumeAutomatic,
    ResumeSuspend,
    LidStateChanged(LidState),
    DisplayStateChanged(DisplayState),
    MonitorPowerChanged(bool),
    PowerSourceChanged(PowerSource),
    DisplayConfigurationChanged,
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
    pub trigger_refresh: bool,
}

/// Pure, cross-platform state machine tracking Modern Standby, sleep, session lock/RDP,
/// and bounded wake/hotplug refresh retries.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct LifecycleState {
    suspended: bool,
    display_off: bool,
    session_locked: bool,
    session_disconnected: bool,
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
        {
            if let Some(&first_delay) = WAKE_RETRY_DELAYS_MS.first() {
                self.wake_retry_step = Some(0);
                actions.schedule_wake_retry_ms = Some(first_delay);
            }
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
                self.cancel_retries(&mut actions);
            }
            LifecycleEvent::Power(PowerEvent::ResumeAutomatic | PowerEvent::ResumeSuspend) => {
                self.suspended = false;
                self.display_off = false;
                actions.trigger_refresh = true;
                self.schedule_retries(&mut actions);
                if check_time_after_sleep {
                    actions.arm_wake_catchup = true;
                }
            }
            LifecycleEvent::Power(PowerEvent::DisplayStateChanged(DisplayState::Off))
            | LifecycleEvent::Power(PowerEvent::MonitorPowerChanged(false)) => {
                self.display_off = true;
                actions.cancel_transitions = true;
                self.cancel_retries(&mut actions);
            }
            LifecycleEvent::Power(PowerEvent::DisplayStateChanged(DisplayState::On))
            | LifecycleEvent::Power(PowerEvent::MonitorPowerChanged(true)) => {
                let woke = self.display_off || self.suspended;
                self.display_off = false;
                self.suspended = false;
                if woke {
                    actions.trigger_refresh = true;
                    self.schedule_retries(&mut actions);
                    if check_time_after_sleep {
                        actions.arm_wake_catchup = true;
                    }
                }
            }
            LifecycleEvent::Power(PowerEvent::DisplayConfigurationChanged)
            | LifecycleEvent::DisplayChange
            | LifecycleEvent::Device(DeviceEvent::MonitorArrived | DeviceEvent::MonitorRemoved) => {
                if !self.suspended && !self.display_off && !self.session_disconnected {
                    actions.trigger_refresh = true;
                    self.schedule_retries(&mut actions);
                }
            }
            LifecycleEvent::Power(
                PowerEvent::DisplayStateChanged(DisplayState::Dimmed | DisplayState::Unknown)
                | PowerEvent::LidStateChanged(_)
                | PowerEvent::PowerSourceChanged(_),
            ) => {}
            LifecycleEvent::Session(SessionEvent::Locked) => {
                self.session_locked = true;
                if disable_on_lock_screen {
                    actions.cancel_transitions = true;
                }
                self.cancel_retries(&mut actions);
            }
            LifecycleEvent::Session(SessionEvent::Unlocked) => {
                self.session_locked = false;
                if !self.suspended && !self.display_off && !self.session_disconnected {
                    actions.trigger_refresh = true;
                    self.schedule_retries(&mut actions);
                }
            }
            LifecycleEvent::Session(
                SessionEvent::ConsoleDisconnected | SessionEvent::RemoteDisconnected,
            ) => {
                self.session_disconnected = true;
                actions.cancel_transitions = true;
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

/// Snapshot of battery / AC line status.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct PowerStatus {
    pub ac_line: PowerSource,
    pub battery_percent: Option<u8>,
    pub battery_saver: bool,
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
    /// Dim all active displays to the configured idle brightness level (`0..=100`).
    DimTo(u8),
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

    /// Exits idle-dimmed state cleanly when the user manually adjusts brightness
    /// while dimmed, discarding the stale snapshot so the user's new brightness is preserved.
    pub fn on_manual_brightness_change(&mut self) -> bool {
        if !self.dimmed {
            return false;
        }
        self.dimmed = false;
        self.saved_brightness.clear();
        self.tracker.reset();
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

        // If blocked (fullscreen/media) while not yet dimmed, suppress entering idle.
        if blocked && !self.dimmed {
            self.tracker.reset();
            return IdleDimmingAction::None;
        }

        match self.tracker.update(idle_duration_ms) {
            Some(IdleTransition::EnteredIdle) => {
                if blocked || self.dimmed {
                    return IdleDimmingAction::None;
                }
                self.saved_brightness.clear();
                for (id, level) in current_monitors {
                    self.saved_brightness.insert(id.clone(), (*level).min(100));
                }
                self.dimmed = true;
                IdleDimmingAction::DimTo(idle_brightness.min(100))
            }
            Some(IdleTransition::ExitedIdle) => {
                if !self.dimmed {
                    return IdleDimmingAction::None;
                }
                self.dimmed = false;
                let restore: Vec<(String, u8)> = std::mem::take(&mut self.saved_brightness)
                    .into_iter()
                    .collect();
                IdleDimmingAction::Restore(restore)
            }
            None => IdleDimmingAction::None,
        }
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
        DEV_BROADCAST_DEVICEINTERFACE_W, DEV_BROADCAST_HDR, HDEVNOTIFY, PBT_APMRESUMEAUTOMATIC,
        PBT_APMRESUMESUSPEND, PBT_APMSUSPEND, PBT_POWERSETTINGCHANGE, WTS_CONSOLE_CONNECT,
        WTS_CONSOLE_DISCONNECT, WTS_REMOTE_CONNECT, WTS_REMOTE_DISCONNECT, WTS_SESSION_LOCK,
        WTS_SESSION_UNLOCK,
    };

    // Standard Windows power setting and device interface GUIDs (from winnt.h / poclass.h / ntddvdeo.h)
    const GUID_LIDSWITCH_STATE_CHANGE: GUID =
        GUID::from_u128(0xBA3E0F4D_B817_4094_A2D1_D56379E6A0F3);
    const GUID_CONSOLE_DISPLAY_STATE: GUID =
        GUID::from_u128(0x6FE69556_704A_47A0_8F24_C28D936FDA47);
    const GUID_MONITOR_POWER_ON: GUID = GUID::from_u128(0x02731015_4510_4526_99E6_E5A17EBD1AEA);
    const GUID_DEVINTERFACE_MONITOR: GUID = GUID::from_u128(0xE6F07B5F_EE97_4A90_B076_33F57BF4EAA7);

    /// RAII guard for Win32 `RegisterPowerSettingNotification` handles.
    pub struct PowerNotificationGuard {
        handles: Vec<HPOWERNOTIFY>,
    }

    impl PowerNotificationGuard {
        /// Register lid-switch, console display state, and monitor power notifications for `hwnd`.
        pub fn register(hwnd: HWND) -> Result<Self, Error> {
            let mut handles = Vec::with_capacity(3);
            for guid in [
                GUID_LIDSWITCH_STATE_CHANGE,
                GUID_CONSOLE_DISPLAY_STATE,
                GUID_MONITOR_POWER_ON,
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

    /// Decode a `WM_POWERBROADCAST` message into a [`PowerEvent`].
    pub fn decode_power_broadcast(wparam: usize, lparam: isize) -> Option<PowerEvent> {
        match wparam as u32 {
            PBT_APMSUSPEND => Some(PowerEvent::Suspend),
            PBT_APMRESUMEAUTOMATIC => Some(PowerEvent::ResumeAutomatic),
            PBT_APMRESUMESUSPEND => Some(PowerEvent::ResumeSuspend),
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
                } else if setting.PowerSetting == GUID_MONITOR_POWER_ON {
                    Some(PowerEvent::MonitorPowerChanged(data != 0))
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

    /// Query current AC/battery power status.
    pub fn query_power_status() -> Option<PowerStatus> {
        unsafe {
            let mut status = SYSTEM_POWER_STATUS::default();
            if GetSystemPowerStatus(&mut status).is_ok() {
                let ac_line = match status.ACLineStatus {
                    0 => PowerSource::Battery,
                    1 => PowerSource::Ac,
                    _ => PowerSource::Unknown,
                };
                let battery_percent = if status.BatteryLifePercent <= 100 {
                    Some(status.BatteryLifePercent)
                } else {
                    None
                };
                Some(PowerStatus {
                    ac_line,
                    battery_percent,
                    battery_saver: status.SystemStatusFlag != 0,
                })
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
                    if let (Some(lat), Some(lon)) = (extract_f64(&lat_pv), extract_f64(&lon_pv)) {
                        if lat.is_finite()
                            && lon.is_finite()
                            && (-90.0..=90.0).contains(&lat)
                            && (-180.0..=180.0).contains(&lon)
                        {
                            return Some((lat, lon));
                        }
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

    /// Queries Windows audio sessions on the default multimedia render endpoint
    /// and returns `true` if any audio session is currently active (playing media).
    /// Intended to be called from a background thread, never on the UI thread.
    fn query_active_audio_session() -> bool {
        use windows::Win32::Media::Audio::{
            eMultimedia, eRender, AudioSessionStateActive, IAudioSessionManager2,
            IMMDeviceEnumerator, MMDeviceEnumerator,
        };
        use windows::Win32::System::Com::{CoCreateInstance, CLSCTX_ALL};

        unsafe {
            let Ok(enumerator): windows::core::Result<IMMDeviceEnumerator> =
                CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL)
            else {
                return false;
            };
            let Ok(device) = enumerator.GetDefaultAudioEndpoint(eRender, eMultimedia) else {
                return false;
            };
            let Ok(manager): windows::core::Result<IAudioSessionManager2> =
                device.Activate(CLSCTX_ALL, None)
            else {
                return false;
            };
            let Ok(session_enum) = manager.GetSessionEnumerator() else {
                return false;
            };
            let Ok(count) = session_enum.GetCount() else {
                return false;
            };
            for i in 0..count {
                if let Ok(session) = session_enum.GetSession(i) {
                    if let Ok(state) = session.GetState() {
                        if state == AudioSessionStateActive {
                            return true;
                        }
                    }
                }
            }
            false
        }
    }

    /// Non-blocking background poller caching whether Windows reports active media playback.
    /// Safe to query from the Win32 UI message loop without stalling.
    pub struct MediaPlaybackMonitor {
        playing: std::sync::Arc<std::sync::atomic::AtomicBool>,
        stop: std::sync::Arc<std::sync::atomic::AtomicBool>,
        handle: Option<std::thread::JoinHandle<()>>,
    }

    impl MediaPlaybackMonitor {
        pub fn start() -> Self {
            use std::sync::atomic::{AtomicBool, Ordering};
            use std::sync::Arc;
            use std::time::Duration;
            use windows::Win32::System::Com::{
                CoInitializeEx, CoUninitialize, COINIT_MULTITHREADED,
            };

            let playing = Arc::new(AtomicBool::new(false));
            let stop = Arc::new(AtomicBool::new(false));
            let playing_bg = Arc::clone(&playing);
            let stop_bg = Arc::clone(&stop);

            let handle = std::thread::Builder::new()
                .name("tt-media-poller".into())
                .spawn(move || unsafe {
                    let hr = CoInitializeEx(None, COINIT_MULTITHREADED);
                    let should_uninit = hr.is_ok();
                    while !stop_bg.load(Ordering::Relaxed) {
                        let active = query_active_audio_session();
                        playing_bg.store(active, Ordering::Relaxed);
                        for _ in 0..20 {
                            if stop_bg.load(Ordering::Relaxed) {
                                break;
                            }
                            std::thread::sleep(Duration::from_millis(100));
                        }
                    }
                    if should_uninit {
                        CoUninitialize();
                    }
                })
                .ok();

            Self {
                playing,
                stop,
                handle,
            }
        }

        pub fn is_media_playing(&self) -> bool {
            self.playing.load(std::sync::atomic::Ordering::Relaxed)
        }
    }

    impl Drop for MediaPlaybackMonitor {
        fn drop(&mut self) {
            self.stop.store(true, std::sync::atomic::Ordering::Relaxed);
            if let Some(handle) = self.handle.take() {
                let _ = handle.join();
            }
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

        // Overlapping MonitorPowerChanged(true) does not duplicate retry scheduling.
        let dup = state.handle_event(
            LifecycleEvent::Power(PowerEvent::MonitorPowerChanged(true)),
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
            IdleDimmingAction::DimTo(10)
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

        // Exceeds timeout, but blocked by fullscreen or media
        assert_eq!(
            ctrl.poll(900_000, true, 5, true, &monitors, 15),
            IdleDimmingAction::None
        );
        assert!(!ctrl.is_dimmed());

        // Unblocked while still idle -> enters idle
        assert_eq!(
            ctrl.poll(905_000, true, 5, false, &monitors, 15),
            IdleDimmingAction::DimTo(15)
        );
        assert!(ctrl.is_dimmed());
    }

    #[test]
    fn idle_dimming_controller_manual_adjustment_exits_cleanly_without_restoring_stale_snapshot() {
        let mut ctrl = IdleDimmingController::new();
        let monitors = vec![("m1".to_string(), 80)];

        assert_eq!(
            ctrl.poll(300_000, true, 5, false, &monitors, 10),
            IdleDimmingAction::DimTo(10)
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
            IdleDimmingAction::DimTo(10)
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
}
