pub mod autolaunch;
pub mod cli;
pub mod error;
pub mod hotkey;
pub mod pipe;
pub mod single_instance;
pub mod udp;
pub mod window;

pub use autolaunch::{
    build_launch_command, disable, enable_current_exe, is_autolaunch_enabled,
    read_autolaunch_command, remove_autolaunch, set_autolaunch, APP_VALUE_NAME, RUN_KEY_PATH,
};
pub use cli::{
    deserialize_command, format_help_text, parse_args, parse_args_strict, parse_vcp_arg,
    serialize_command, BrightnessOp, CliArgs, VcpArg,
};
pub use error::PlatformError;
pub use hotkey::{
    apply_offset, format_accelerator, format_vk_token, hotkey_action_allows_repeat, is_modifier_vk,
    modifiers_for_action, parse_accelerator, parse_cycle_value, register_hotkey, unregister_hotkey,
    HotkeyCombo, HotkeyCycleState, HotkeyParseError, MOD_ALT, MOD_CONTROL, MOD_NOREPEAT, MOD_SHIFT,
    MOD_WIN, VK_BRIGHTNESS_DOWN, VK_BRIGHTNESS_UP,
};
pub use pipe::{
    parse_pipe_line, parse_pipe_line_strict, send_pipe_command, split_command_line,
    NamedPipeServer, PipeRequest, DEFAULT_PIPE_NAME,
};
pub use single_instance::{
    decode_copydata, find_window_and_forward, send_copydata_command, SingleInstanceGuard,
    COPYDATA_CLI_MAGIC, DEFAULT_MUTEX_NAME,
};
pub use udp::{UdpCommandServer, DEFAULT_UDP_PORT};
pub use window::{
    compute_taskbar_wheel_step, is_point_over_taskbar, is_tray_window_class, point_in_rect,
    wheel_delta_to_brightness_step, TaskbarRect, TaskbarRectCache, TrayIconRectCache,
};
