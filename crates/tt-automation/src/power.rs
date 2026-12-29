//! Power, sleep/resume, lid state, idle tracking, and Win32 notification helpers.

use serde::{Deserialize, Serialize};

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

#[cfg(windows)]
mod win32 {
    use super::*;
    use windows::core::{Error, GUID};
    use windows::Win32::Foundation::HWND;
    use windows::Win32::System::Power::{
        GetSystemPowerStatus, RegisterPowerSettingNotification, UnregisterPowerSettingNotification,
        HPOWERNOTIFY, POWERBROADCAST_SETTING, SYSTEM_POWER_STATUS,
    };
    use windows::Win32::System::SystemInformation::GetTickCount;
    use windows::Win32::UI::Input::KeyboardAndMouse::{GetLastInputInfo, LASTINPUTINFO};
    use windows::Win32::UI::WindowsAndMessaging::{
        DEVICE_NOTIFY_WINDOW_HANDLE, PBT_APMRESUMEAUTOMATIC, PBT_APMRESUMESUSPEND, PBT_APMSUSPEND,
        PBT_POWERSETTINGCHANGE,
    };

    // Standard Windows power setting GUIDs (from winnt.h / poclass.h)
    const GUID_LIDSWITCH_STATE_CHANGE: GUID =
        GUID::from_u128(0xBA3E0F4D_B817_4094_A2D1_D56379E6A0F3);
    const GUID_CONSOLE_DISPLAY_STATE: GUID =
        GUID::from_u128(0x6FE69556_704A_47A0_8F24_C28D936FDA47);
    const GUID_MONITOR_POWER_ON: GUID = GUID::from_u128(0x02731015_4510_4526_99E6_E5A17EBD1AEA);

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
                let now = GetTickCount();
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
}

#[cfg(windows)]
pub use win32::{
    decode_power_broadcast, query_idle_duration_ms, query_power_status, PowerNotificationGuard,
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
}
