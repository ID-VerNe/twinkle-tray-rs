use std::collections::{HashMap, VecDeque};
use std::sync::{Arc, Mutex};

use accesskit::{
    Action, ActionHandler, ActionRequest, ActivationHandler, Live, Node, NodeId, Rect, Role,
    Toggled, Tree, TreeUpdate,
};
use tt_core::{AppSettings, BackdropMode, MonitorInfo, OverlayStyle, ThemeMode};
use windows::Win32::Foundation::{HWND, LPARAM, WPARAM};
use windows::Win32::Graphics::Direct2D::Common::D2D_RECT_F;
use windows::Win32::UI::WindowsAndMessaging::PostMessageW;

use crate::ipc::WorkerStatus;
use crate::renderer::{
    panel_footer_title, EmptyDisplayReason, IntroHit, IntroLayout, PanelHit, PanelLayout,
    PanelStrings, SettingsHit, SettingsLayout, SettingsTab,
};

pub const PANEL_ROOT_ID: NodeId = NodeId(0x1000_0001);
pub const PANEL_STATUS_ID: NodeId = NodeId(0x1000_0002);
pub const PANEL_EMPTY_MSG_ID: NodeId = NodeId(0x1000_0003);
pub const SETTINGS_ROOT_ID: NodeId = NodeId(0x2000_0001);
pub const SETTINGS_TABLIST_ID: NodeId = NodeId(0x2000_0002);
pub const SETTINGS_STATUS_ID: NodeId = NodeId(0x2000_0003);
pub const OVERLAY_ROOT_ID: NodeId = NodeId(0x3000_0001);
pub const OVERLAY_STATUS_ID: NodeId = NodeId(0x3000_0002);
pub const INTRO_ROOT_ID: NodeId = NodeId(0x4000_0001);
pub const INTRO_DESC_ID: NodeId = NodeId(0x4000_0002);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum A11yWindowKind {
    Panel,
    Settings,
    Overlay,
    Intro,
}

#[derive(Debug, Clone)]
pub struct A11yActionEvent {
    pub window: A11yWindowKind,
    pub request: ActionRequest,
}

/// Thread-safe queue used by `accesskit::ActionHandler` callbacks so COM/UIA calls never
/// re-entrantly borrow `RefCell<AppState>`.
#[derive(Clone)]
pub struct A11yActionQueue {
    events: Arc<Mutex<VecDeque<A11yActionEvent>>>,
    target_hwnd_raw: isize,
    action_msg: u32,
}

impl A11yActionQueue {
    pub fn new(target_hwnd_raw: isize, action_msg: u32) -> Self {
        Self {
            events: Arc::new(Mutex::new(VecDeque::new())),
            target_hwnd_raw,
            action_msg,
        }
    }

    pub fn handler(&self, window: A11yWindowKind) -> QueuedActionHandler {
        QueuedActionHandler {
            window,
            events: Arc::clone(&self.events),
            target_hwnd_raw: self.target_hwnd_raw,
            action_msg: self.action_msg,
        }
    }

    pub fn drain(&self) -> Vec<A11yActionEvent> {
        let mut out = Vec::new();
        if let Ok(mut guard) = self.events.lock() {
            while let Some(ev) = guard.pop_front() {
                out.push(ev);
            }
        }
        out
    }
}

pub struct QueuedActionHandler {
    window: A11yWindowKind,
    events: Arc<Mutex<VecDeque<A11yActionEvent>>>,
    target_hwnd_raw: isize,
    action_msg: u32,
}

impl ActionHandler for QueuedActionHandler {
    fn do_action(&mut self, request: ActionRequest) {
        if let Ok(mut guard) = self.events.lock() {
            guard.push_back(A11yActionEvent {
                window: self.window,
                request,
            });
        }
        if self.target_hwnd_raw != 0 {
            unsafe {
                let _ = PostMessageW(
                    HWND(self.target_hwnd_raw as *mut _),
                    self.action_msg,
                    WPARAM(0),
                    LPARAM(0),
                );
            }
        }
    }
}

/// Re-entrancy-safe `ActivationHandler` returning an initial root tree immediately and posting
/// a deferred refresh message so the full tree is built outside `WM_GETOBJECT`.
pub struct DeferredActivationHandler {
    root_id: NodeId,
    title: String,
    notify_hwnd_raw: isize,
    refresh_msg: u32,
    window_kind_param: usize,
}

impl DeferredActivationHandler {
    pub fn new(
        root_id: NodeId,
        title: impl Into<String>,
        notify_hwnd_raw: isize,
        refresh_msg: u32,
        window_kind_param: usize,
    ) -> Self {
        Self {
            root_id,
            title: title.into(),
            notify_hwnd_raw,
            refresh_msg,
            window_kind_param,
        }
    }
}

impl ActivationHandler for DeferredActivationHandler {
    fn request_initial_tree(&mut self) -> Option<TreeUpdate> {
        if self.notify_hwnd_raw != 0 {
            unsafe {
                let _ = PostMessageW(
                    HWND(self.notify_hwnd_raw as *mut _),
                    self.refresh_msg,
                    WPARAM(self.window_kind_param),
                    LPARAM(0),
                );
            }
        }
        let mut root = Node::new(Role::Window);
        root.set_label(self.title.clone());
        Some(TreeUpdate {
            nodes: vec![(self.root_id, root)],
            tree: Some(Tree::new(self.root_id)),
            focus: self.root_id,
        })
    }
}

fn fnv1a_64(tag: u64, parts: &[&[u8]]) -> NodeId {
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325 ^ tag.wrapping_mul(0x9e37_79b9_7f4a_7c15);
    for part in parts {
        for &b in *part {
            hash ^= b as u64;
            hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
        }
        hash ^= 0xff;
        hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
    }
    // Keep high bit clear of fixed root constants and never return 0.
    NodeId((hash | 0x8000_0000_0000_0000).max(1))
}

pub fn panel_monitor_group_id(monitor_id: &str) -> NodeId {
    fnv1a_64(0x01, &[monitor_id.as_bytes()])
}

pub fn panel_hit_node_id(hit: &PanelHit) -> NodeId {
    match hit {
        PanelHit::None => PANEL_ROOT_ID,
        PanelHit::BannerRetry => fnv1a_64(0x10, &[b"banner_retry"]),
        PanelHit::BannerReenableDdc => fnv1a_64(0x10, &[b"banner_reenable"]),
        PanelHit::BannerDismiss => fnv1a_64(0x10, &[b"banner_dismiss"]),
        PanelHit::BrightnessSlider(id) => fnv1a_64(0x11, &[id.as_bytes()]),
        PanelHit::ContrastSlider(id) => fnv1a_64(0x12, &[id.as_bytes()]),
        PanelHit::VolumeSlider(id) => fnv1a_64(0x13, &[id.as_bytes()]),
        PanelHit::SdrSlider(id) => fnv1a_64(0x14, &[id.as_bytes()]),
        PanelHit::MuteToggle(id) => fnv1a_64(0x15, &[id.as_bytes()]),
        PanelHit::InputButton(id, code) => fnv1a_64(0x16, &[id.as_bytes(), &code.to_le_bytes()]),
        PanelHit::PowerButton(id) => fnv1a_64(0x17, &[id.as_bytes()]),
        PanelHit::FeaturesToggle(id) => fnv1a_64(0x18, &[id.as_bytes()]),
        PanelHit::FooterPowerButton => fnv1a_64(0x19, &[b"footer_power"]),
        PanelHit::LinkButton => fnv1a_64(0x19, &[b"footer_link"]),
        PanelHit::RefreshButton => fnv1a_64(0x19, &[b"footer_refresh"]),
        PanelHit::SettingsButton => fnv1a_64(0x19, &[b"footer_settings"]),
        PanelHit::RetryButton => fnv1a_64(0x19, &[b"empty_retry"]),
        PanelHit::TroubleshootingLink => fnv1a_64(0x19, &[b"empty_troubleshoot"]),
        PanelHit::EmptyOpenSettings => fnv1a_64(0x19, &[b"empty_open_settings"]),
    }
}

pub fn intro_hit_node_id(hit: IntroHit) -> NodeId {
    match hit {
        IntroHit::None => INTRO_ROOT_ID,
        IntroHit::OpenPanel => fnv1a_64(0x30, &[b"intro_open_panel"]),
        IntroHit::Dismiss => fnv1a_64(0x30, &[b"intro_dismiss"]),
    }
}

pub fn settings_hit_node_id(hit: SettingsHit) -> NodeId {
    if hit == SettingsHit::None {
        return SETTINGS_ROOT_ID;
    }
    let key = format!("{hit:?}");
    fnv1a_64(0x20, &[key.as_bytes()])
}

pub fn dip_rect_to_physical(r: D2D_RECT_F, scale: f64) -> Rect {
    Rect {
        x0: r.left as f64 * scale,
        y0: r.top as f64 * scale,
        x1: r.right as f64 * scale,
        y1: r.bottom as f64 * scale,
    }
}

fn union_rects(rects: &[D2D_RECT_F]) -> D2D_RECT_F {
    let mut out = D2D_RECT_F {
        left: f32::INFINITY,
        top: f32::INFINITY,
        right: f32::NEG_INFINITY,
        bottom: f32::NEG_INFINITY,
    };
    for r in rects {
        out.left = out.left.min(r.left);
        out.top = out.top.min(r.top);
        out.right = out.right.max(r.right);
        out.bottom = out.bottom.max(r.bottom);
    }
    if !out.left.is_finite() {
        return D2D_RECT_F {
            left: 0.0,
            top: 0.0,
            right: 0.0,
            bottom: 0.0,
        };
    }
    out
}

fn display_name_for<'a>(m: &'a MonitorInfo, settings: &'a AppSettings) -> &'a str {
    settings
        .custom_names
        .get(&m.key)
        .map(String::as_str)
        .filter(|s| !s.trim().is_empty())
        .unwrap_or(&m.name)
}

#[allow(clippy::too_many_arguments)]
pub fn build_panel_tree_update(
    layout: &PanelLayout,
    monitors: &[MonitorInfo],
    settings: &AppSettings,
    worker_status: WorkerStatus,
    focused: &PanelHit,
    strings: &PanelStrings,
    dpi: f32,
) -> (TreeUpdate, HashMap<NodeId, PanelHit>) {
    let scale = (dpi.max(96.0) / 96.0) as f64;
    let mut nodes: Vec<(NodeId, Node)> = Vec::new();
    let mut root_children: Vec<NodeId> = Vec::new();
    let mut node_map: HashMap<NodeId, PanelHit> = HashMap::new();

    // Banner buttons
    if let Some(r) = layout.banner_retry_rect {
        let hit = PanelHit::BannerRetry;
        let id = panel_hit_node_id(&hit);
        let mut n = Node::new(Role::Button);
        n.set_label(strings.retry.as_ref());
        n.set_bounds(dip_rect_to_physical(r, scale));
        n.add_action(Action::Click);
        n.add_action(Action::Focus);
        nodes.push((id, n));
        root_children.push(id);
        node_map.insert(id, hit);
    }
    if let Some(r) = layout.banner_reenable_rect {
        let hit = PanelHit::BannerReenableDdc;
        let id = panel_hit_node_id(&hit);
        let mut n = Node::new(Role::Button);
        n.set_label(strings.reenable_ddc_label.as_ref());
        n.set_bounds(dip_rect_to_physical(r, scale));
        n.add_action(Action::Click);
        n.add_action(Action::Focus);
        nodes.push((id, n));
        root_children.push(id);
        node_map.insert(id, hit);
    }
    if let Some(r) = layout.banner_dismiss_rect {
        let hit = PanelHit::BannerDismiss;
        let id = panel_hit_node_id(&hit);
        let mut n = Node::new(Role::Button);
        n.set_label(strings.dismiss_label.as_ref());
        n.set_bounds(dip_rect_to_physical(r, scale));
        n.add_action(Action::Click);
        n.add_action(Action::Focus);
        nodes.push((id, n));
        root_children.push(id);
        node_map.insert(id, hit);
    }

    // Monitor groups
    for row in &layout.rows {
        let monitor = monitors.iter().find(|m| m.id == row.monitor_id);
        let mon_name = monitor
            .map(|m| display_name_for(m, settings))
            .unwrap_or(row.monitor_id.as_str());
        let group_id = panel_monitor_group_id(&row.monitor_id);
        let mut group_children = Vec::new();
        let mut group_rects = vec![row.name_rect, row.brightness_slider.hit];

        if let Some(r) = row.power_btn_rect {
            group_rects.push(r);
            let hit = PanelHit::PowerButton(row.monitor_id.clone());
            let id = panel_hit_node_id(&hit);
            let mut n = Node::new(Role::Switch);
            n.set_label(format!("{mon_name} {}", strings.feat_power_title));
            n.set_bounds(dip_rect_to_physical(r, scale));
            let on = monitor.map(|m| m.power_on).unwrap_or(true);
            n.set_toggled(if on { Toggled::True } else { Toggled::False });
            n.add_action(Action::Click);
            n.add_action(Action::Focus);
            nodes.push((id, n));
            group_children.push(id);
            node_map.insert(id, hit);
        }

        if let Some(r) = row.features_toggle_rect {
            group_rects.push(r);
            let hit = PanelHit::FeaturesToggle(row.monitor_id.clone());
            let id = panel_hit_node_id(&hit);
            let mut n = Node::new(Role::Button);
            n.set_label(format!("{mon_name} {}", strings.nav_features));
            n.set_bounds(dip_rect_to_physical(r, scale));
            let expanded = row.contrast_slider.is_some()
                || row.volume_slider.is_some()
                || row.sdr_slider.is_some()
                || !row.input_pills.is_empty();
            n.set_toggled(if expanded {
                Toggled::True
            } else {
                Toggled::False
            });
            n.add_action(Action::Click);
            n.add_action(Action::Focus);
            nodes.push((id, n));
            group_children.push(id);
            node_map.insert(id, hit);
        }

        // Brightness slider
        {
            let hit = PanelHit::BrightnessSlider(row.monitor_id.clone());
            let id = panel_hit_node_id(&hit);
            let mut n = Node::new(Role::Slider);
            n.set_label(format!("{mon_name} {}", strings.brightness_label));
            n.set_bounds(dip_rect_to_physical(row.brightness_slider.hit, scale));
            n.set_min_numeric_value(0.0);
            n.set_max_numeric_value(100.0);
            n.set_numeric_value_step(1.0);
            n.set_numeric_value(monitor.map(|m| m.brightness as f64).unwrap_or(0.0));
            n.add_action(Action::Focus);
            n.add_action(Action::SetValue);
            n.add_action(Action::Increment);
            n.add_action(Action::Decrement);
            nodes.push((id, n));
            group_children.push(id);
            node_map.insert(id, hit);
        }

        if let Some(cs) = row.contrast_slider {
            group_rects.push(cs.hit);
            let hit = PanelHit::ContrastSlider(row.monitor_id.clone());
            let id = panel_hit_node_id(&hit);
            let mut n = Node::new(Role::Slider);
            n.set_label(format!("{mon_name} {}", strings.contrast_label));
            n.set_bounds(dip_rect_to_physical(cs.hit, scale));
            n.set_min_numeric_value(0.0);
            n.set_max_numeric_value(100.0);
            n.set_numeric_value_step(1.0);
            n.set_numeric_value(monitor.map(|m| m.contrast as f64).unwrap_or(0.0));
            n.add_action(Action::Focus);
            n.add_action(Action::SetValue);
            n.add_action(Action::Increment);
            n.add_action(Action::Decrement);
            nodes.push((id, n));
            group_children.push(id);
            node_map.insert(id, hit);
        }

        if let Some(r) = row.mute_btn_rect {
            group_rects.push(r);
            let hit = PanelHit::MuteToggle(row.monitor_id.clone());
            let id = panel_hit_node_id(&hit);
            let mut n = Node::new(Role::Switch);
            n.set_label(format!("{mon_name} Mute"));
            n.set_bounds(dip_rect_to_physical(r, scale));
            let muted = monitor.map(|m| m.muted).unwrap_or(false);
            n.set_toggled(if muted { Toggled::True } else { Toggled::False });
            n.add_action(Action::Click);
            n.add_action(Action::Focus);
            nodes.push((id, n));
            group_children.push(id);
            node_map.insert(id, hit);
        }

        if let Some(vs) = row.volume_slider {
            group_rects.push(vs.hit);
            let hit = PanelHit::VolumeSlider(row.monitor_id.clone());
            let id = panel_hit_node_id(&hit);
            let mut n = Node::new(Role::Slider);
            n.set_label(format!("{mon_name} {}", strings.volume_label));
            n.set_bounds(dip_rect_to_physical(vs.hit, scale));
            n.set_min_numeric_value(0.0);
            n.set_max_numeric_value(100.0);
            n.set_numeric_value_step(1.0);
            n.set_numeric_value(monitor.map(|m| m.volume as f64).unwrap_or(0.0));
            n.add_action(Action::Focus);
            n.add_action(Action::SetValue);
            n.add_action(Action::Increment);
            n.add_action(Action::Decrement);
            nodes.push((id, n));
            group_children.push(id);
            node_map.insert(id, hit);
        }

        if let Some(ss) = row.sdr_slider {
            group_rects.push(ss.hit);
            let hit = PanelHit::SdrSlider(row.monitor_id.clone());
            let id = panel_hit_node_id(&hit);
            let mut n = Node::new(Role::Slider);
            n.set_label(format!("{mon_name} {}", strings.sdr_label));
            n.set_bounds(dip_rect_to_physical(ss.hit, scale));
            n.set_min_numeric_value(0.0);
            n.set_max_numeric_value(100.0);
            n.set_numeric_value_step(1.0);
            let sdr_pct = monitor
                .and_then(|m| m.sdr_white_level_nits)
                .map(tt_core::sdr_nits_to_percent)
                .unwrap_or(50);
            n.set_numeric_value(sdr_pct as f64);
            n.add_action(Action::Focus);
            n.add_action(Action::SetValue);
            n.add_action(Action::Increment);
            n.add_action(Action::Decrement);
            nodes.push((id, n));
            group_children.push(id);
            node_map.insert(id, hit);
        }

        for pill in &row.input_pills {
            group_rects.push(pill.rect);
            let hit = PanelHit::InputButton(row.monitor_id.clone(), pill.code);
            let id = panel_hit_node_id(&hit);
            let mut n = Node::new(Role::Button);
            n.set_label(format!(
                "{mon_name} {} {}",
                strings.inputs_label, pill.label
            ));
            n.set_bounds(dip_rect_to_physical(pill.rect, scale));
            let active = monitor.and_then(|m| m.current_input) == Some(pill.code);
            n.set_toggled(if active {
                Toggled::True
            } else {
                Toggled::False
            });
            n.add_action(Action::Click);
            n.add_action(Action::Focus);
            nodes.push((id, n));
            group_children.push(id);
            node_map.insert(id, hit);
        }

        let mut group = Node::new(Role::Group);
        group.set_label(mon_name);
        group.set_bounds(dip_rect_to_physical(union_rects(&group_rects), scale));
        group.set_children(group_children);
        nodes.push((group_id, group));
        root_children.push(group_id);
    }

    if let Some(reason) = layout.empty_reason {
        let mut msg = Node::new(Role::Label);
        let text = match reason {
            EmptyDisplayReason::NoDisplays => strings.no_monitors.to_string(),
            EmptyDisplayReason::NoCompatibleDisplays => format!(
                "{} {}",
                strings.no_compatible_displays, strings.empty_ddc_osd_hint
            ),
            EmptyDisplayReason::AllDisplaysHidden => strings.empty_all_hidden.to_string(),
        };
        msg.set_label(text);
        msg.set_bounds(dip_rect_to_physical(layout.viewport, scale));
        nodes.push((PANEL_EMPTY_MSG_ID, msg));
        root_children.push(PANEL_EMPTY_MSG_ID);
    }

    if let Some(r) = layout.empty_settings_rect {
        let hit = PanelHit::EmptyOpenSettings;
        let id = panel_hit_node_id(&hit);
        let mut n = Node::new(Role::Button);
        n.set_label(strings.empty_open_settings_label.as_ref());
        n.set_bounds(dip_rect_to_physical(r, scale));
        n.add_action(Action::Click);
        n.add_action(Action::Focus);
        nodes.push((id, n));
        root_children.push(id);
        node_map.insert(id, hit);
    }

    if let Some(r) = layout.empty_retry_rect {
        let hit = PanelHit::RetryButton;
        let id = panel_hit_node_id(&hit);
        let mut n = Node::new(Role::Button);
        n.set_label(strings.retry.as_ref());
        n.set_bounds(dip_rect_to_physical(r, scale));
        n.add_action(Action::Click);
        n.add_action(Action::Focus);
        nodes.push((id, n));
        root_children.push(id);
        node_map.insert(id, hit);
    }

    if let Some(r) = layout.empty_troubleshoot_rect {
        let hit = PanelHit::TroubleshootingLink;
        let id = panel_hit_node_id(&hit);
        let mut n = Node::new(Role::Link);
        n.set_label(strings.troubleshooting_link_label.as_ref());
        n.set_bounds(dip_rect_to_physical(r, scale));
        n.add_action(Action::Click);
        n.add_action(Action::Focus);
        nodes.push((id, n));
        root_children.push(id);
        node_map.insert(id, hit);
    }

    // Live worker status node
    {
        let mut status = Node::new(Role::Status);
        status.set_label(panel_footer_title(worker_status, strings));
        status.set_live(Live::Polite);
        status.set_bounds(dip_rect_to_physical(layout.footer_rect, scale));
        nodes.push((PANEL_STATUS_ID, status));
        root_children.push(PANEL_STATUS_ID);
    }

    // Footer buttons
    let footer_buttons = [
        (
            PanelHit::FooterPowerButton,
            layout.power_btn,
            strings.sleep_tooltip.as_ref(),
            Role::Button,
            None,
        ),
        (
            PanelHit::LinkButton,
            layout.link_btn,
            strings.link_tooltip.as_ref(),
            Role::Switch,
            Some(settings.linked_levels),
        ),
        (
            PanelHit::RefreshButton,
            layout.refresh_btn,
            strings.refresh_tooltip.as_ref(),
            Role::Button,
            None,
        ),
        (
            PanelHit::SettingsButton,
            layout.settings_btn,
            strings.settings_tooltip.as_ref(),
            Role::Button,
            None,
        ),
    ];
    for (hit, r, label, role, toggled) in footer_buttons {
        let id = panel_hit_node_id(&hit);
        let mut n = Node::new(role);
        n.set_label(label);
        n.set_bounds(dip_rect_to_physical(r, scale));
        if let Some(on) = toggled {
            n.set_toggled(if on { Toggled::True } else { Toggled::False });
        }
        n.add_action(Action::Click);
        n.add_action(Action::Focus);
        nodes.push((id, n));
        root_children.push(id);
        node_map.insert(id, hit);
    }

    let mut root = Node::new(Role::Window);
    root.set_label(strings.title.as_ref());
    root.set_bounds(dip_rect_to_physical(
        D2D_RECT_F {
            left: 0.0,
            top: 0.0,
            right: layout.width,
            bottom: layout.height,
        },
        scale,
    ));
    root.set_children(root_children);
    nodes.push((PANEL_ROOT_ID, root));

    let focus_id = if *focused != PanelHit::None {
        let id = panel_hit_node_id(focused);
        if node_map.contains_key(&id) {
            id
        } else {
            PANEL_ROOT_ID
        }
    } else {
        PANEL_ROOT_ID
    };

    (
        TreeUpdate {
            nodes,
            tree: Some(Tree::new(PANEL_ROOT_ID)),
            focus: focus_id,
        },
        node_map,
    )
}

#[allow(clippy::too_many_arguments)]
pub fn build_settings_tree_update(
    layout: &SettingsLayout,
    settings: &AppSettings,
    monitors: &[MonitorInfo],
    focused: SettingsHit,
    live_status_text: &str,
    strings: &PanelStrings,
    dpi: f32,
) -> (TreeUpdate, HashMap<NodeId, SettingsHit>) {
    let scale = (dpi.max(96.0) / 96.0) as f64;
    let mut nodes: Vec<(NodeId, Node)> = Vec::new();
    let mut root_children: Vec<NodeId> = Vec::new();
    let mut tab_children: Vec<NodeId> = Vec::new();
    let mut node_map: HashMap<NodeId, SettingsHit> = HashMap::new();

    for (hit, r) in layout.focus_order(settings) {
        let id = settings_hit_node_id(hit);
        let (role, label, toggled, selected) =
            describe_settings_hit(hit, settings, monitors, strings);
        let mut n = Node::new(role);
        n.set_label(label);
        n.set_bounds(dip_rect_to_physical(r, scale));
        if let Some(on) = toggled {
            n.set_toggled(if on { Toggled::True } else { Toggled::False });
        }
        if let Some(sel) = selected {
            n.set_selected(sel);
        }
        n.add_action(Action::Click);
        n.add_action(Action::Focus);
        nodes.push((id, n));
        node_map.insert(id, hit);

        if matches!(hit, SettingsHit::Tab(_)) {
            tab_children.push(id);
        } else {
            root_children.push(id);
        }
    }

    let mut tablist = Node::new(Role::TabList);
    tablist.set_label(strings.settings_tooltip.as_ref());
    tablist.set_bounds(dip_rect_to_physical(layout.sidebar_rect, scale));
    tablist.set_children(tab_children);
    nodes.push((SETTINGS_TABLIST_ID, tablist));
    root_children.insert(0, SETTINGS_TABLIST_ID);

    // Live status node for update progress / save warnings / diagnostic report status
    {
        let mut status = Node::new(Role::Status);
        status.set_label(live_status_text);
        status.set_live(Live::Polite);
        status.set_bounds(dip_rect_to_physical(
            D2D_RECT_F {
                left: layout.content_left,
                top: layout.height - 52.0,
                right: layout.content_right,
                bottom: layout.height - 14.0,
            },
            scale,
        ));
        nodes.push((SETTINGS_STATUS_ID, status));
        root_children.push(SETTINGS_STATUS_ID);
    }

    let mut root = Node::new(Role::Window);
    root.set_label(format!("{} — {}", strings.title, strings.settings_tooltip));
    root.set_bounds(dip_rect_to_physical(
        D2D_RECT_F {
            left: 0.0,
            top: 0.0,
            right: layout.width,
            bottom: layout.height,
        },
        scale,
    ));
    root.set_children(root_children);
    nodes.push((SETTINGS_ROOT_ID, root));

    let focus_id = if focused != SettingsHit::None {
        let id = settings_hit_node_id(focused);
        if node_map.contains_key(&id) {
            id
        } else {
            SETTINGS_ROOT_ID
        }
    } else {
        SETTINGS_ROOT_ID
    };

    (
        TreeUpdate {
            nodes,
            tree: Some(Tree::new(SETTINGS_ROOT_ID)),
            focus: focus_id,
        },
        node_map,
    )
}

fn describe_settings_hit(
    hit: SettingsHit,
    settings: &AppSettings,
    monitors: &[MonitorInfo],
    s: &PanelStrings,
) -> (Role, String, Option<bool>, Option<bool>) {
    let mon_name = |i: usize| -> String {
        monitors
            .get(i)
            .map(|m| display_name_for(m, settings).to_string())
            .unwrap_or_else(|| format!("Monitor {}", i + 1))
    };
    let mon_key = |i: usize| -> Option<&str> { monitors.get(i).map(|m| m.key.as_str()) };
    match hit {
        SettingsHit::None => (Role::Unknown, String::new(), None, None),
        SettingsHit::Tab(tab) => (
            Role::Tab,
            tab.label(s).to_string(),
            None,
            Some(false), // updated below if needed; caller sets selected? Let's check active_tab via label!
        ),
        SettingsHit::DismissSettingsWarning => {
            (Role::Button, s.dismiss_label.to_string(), None, None)
        }
        SettingsHit::LanguageSelector => {
            let current = if settings.language.eq_ignore_ascii_case("system") {
                s.language_system_label.as_ref()
            } else {
                tt_i18n::LANGUAGES
                    .iter()
                    .find(|l| l.code.eq_ignore_ascii_case(&settings.language))
                    .map(|l| l.name)
                    .unwrap_or(s.language_system_label.as_ref())
            };
            (
                Role::Button,
                format!("{}: {current}", s.language_label),
                None,
                None,
            )
        }
        SettingsHit::LanguageOption(i) => {
            let (label, selected) = if i == 0 {
                (
                    s.language_system_label.as_ref(),
                    settings.language.eq_ignore_ascii_case("system"),
                )
            } else if let Some(lang) = tt_i18n::LANGUAGES.get(i - 1) {
                (lang.name, settings.language.eq_ignore_ascii_case(lang.code))
            } else {
                (s.language_system_label.as_ref(), false)
            };
            (Role::ListBoxOption, label.to_string(), None, Some(selected))
        }
        SettingsHit::ThemeSystem => (
            Role::Button,
            format!("{}: {}", s.theme_label, s.theme_system_label),
            Some(settings.theme == ThemeMode::System),
            None,
        ),
        SettingsHit::ThemeDark => (
            Role::Button,
            format!("{}: {}", s.theme_label, s.theme_dark_label),
            Some(settings.theme == ThemeMode::Dark),
            None,
        ),
        SettingsHit::ThemeLight => (
            Role::Button,
            format!("{}: {}", s.theme_label, s.theme_light_label),
            Some(settings.theme == ThemeMode::Light),
            None,
        ),
        SettingsHit::BackdropMica => (
            Role::Button,
            format!("{}: {}", s.backdrop_label, s.backdrop_mica_label),
            Some(settings.backdrop == BackdropMode::Mica),
            None,
        ),
        SettingsHit::BackdropAcrylic => (
            Role::Button,
            format!("{}: {}", s.backdrop_label, s.backdrop_acrylic_label),
            Some(settings.backdrop == BackdropMode::Acrylic),
            None,
        ),
        SettingsHit::BackdropSolid => (
            Role::Button,
            format!("{}: {}", s.backdrop_label, s.backdrop_solid_label),
            Some(settings.backdrop == BackdropMode::Solid),
            None,
        ),
        SettingsHit::OverlayStyleWin11 => (
            Role::Button,
            format!("{}: {}", s.overlay_style_label, s.overlay_win11_label),
            Some(settings.overlay_style == OverlayStyle::Win11),
            None,
        ),
        SettingsHit::OverlayStyleClassic => (
            Role::Button,
            format!("{}: {}", s.overlay_style_label, s.overlay_classic_label),
            Some(settings.overlay_style == OverlayStyle::Classic),
            None,
        ),
        SettingsHit::TrayStyleSun => (
            Role::Button,
            format!("{}: {}", s.tray_style_label, s.tray_sun_label),
            Some(settings.tray_icon_style != "percent"),
            None,
        ),
        SettingsHit::TrayStylePercent => (
            Role::Button,
            format!("{}: {}", s.tray_style_label, s.tray_percent_label),
            Some(settings.tray_icon_style == "percent"),
            None,
        ),
        SettingsHit::SleepActionWindows => (
            Role::Button,
            format!("{}: {}", s.sleep_action_label, s.sleep_windows_label),
            Some(settings.sleep_action != "ddc"),
            None,
        ),
        SettingsHit::SleepActionDdc => (
            Role::Button,
            format!("{}: {}", s.sleep_action_label, s.sleep_ddc_label),
            Some(settings.sleep_action == "ddc"),
            None,
        ),
        SettingsHit::TaskbarPosCycle => (Role::Button, s.taskbar_pos_label.to_string(), None, None),
        SettingsHit::ToggleAutoLaunch => (
            Role::Switch,
            s.auto_launch_label.to_string(),
            Some(settings.auto_launch),
            None,
        ),
        SettingsHit::ToggleLinked => (
            Role::Switch,
            s.linked_brightness_label.to_string(),
            Some(settings.linked_levels),
            None,
        ),
        SettingsHit::TogglePercentage => (
            Role::Switch,
            s.show_percentage_label.to_string(),
            Some(settings.show_percentage),
            None,
        ),
        SettingsHit::ToggleCompactPanel => (
            Role::Switch,
            s.compact_panel_label.to_string(),
            Some(settings.compact_panel),
            None,
        ),
        SettingsHit::ToggleHideClosedLid => (
            Role::Switch,
            s.hide_closed_lid_label.to_string(),
            Some(settings.hide_closed_lid),
            None,
        ),
        SettingsHit::ToggleHardwareRendering => (
            Role::Switch,
            s.hardware_rendering_label.to_string(),
            Some(settings.hardware_rendering),
            None,
        ),
        SettingsHit::ToggleMock => (
            Role::Switch,
            s.use_mock_label.to_string(),
            Some(settings.use_mock_monitors),
            None,
        ),
        SettingsHit::ScrollMinus => (
            Role::Button,
            format!("Decrease {}", s.scroll_step_label),
            None,
            None,
        ),
        SettingsHit::ScrollPlus => (
            Role::Button,
            format!("Increase {}", s.scroll_step_label),
            None,
            None,
        ),
        SettingsHit::OverlayTimeoutMinus => (
            Role::Button,
            format!("Decrease {}", s.overlay_timeout_label),
            None,
            None,
        ),
        SettingsHit::OverlayTimeoutPlus => (
            Role::Button,
            format!("Increase {}", s.overlay_timeout_label),
            None,
            None,
        ),
        SettingsHit::OpenSettingsFile => {
            (Role::Button, s.open_settings_label.to_string(), None, None)
        }
        SettingsHit::ResetSettings => {
            (Role::Button, s.reset_settings_label.to_string(), None, None)
        }
        SettingsHit::ConfirmResetSettings => {
            (Role::Button, s.confirm_reset_label.to_string(), None, None)
        }
        SettingsHit::CancelResetSettings => (Role::Button, s.cancel_label.to_string(), None, None),
        SettingsHit::GenerateReport => (
            Role::Button,
            s.generate_report_label.to_string(),
            None,
            None,
        ),
        SettingsHit::MonitorMoveUp(i) => {
            (Role::Button, format!("Move {} up", mon_name(i)), None, None)
        }
        SettingsHit::MonitorMoveDown(i) => (
            Role::Button,
            format!("Move {} down", mon_name(i)),
            None,
            None,
        ),
        SettingsHit::MonitorRename(i) => (
            Role::Button,
            format!("{} {}", s.rename_label, mon_name(i)),
            None,
            None,
        ),
        SettingsHit::MonitorCycleVcp(i) => (
            Role::Button,
            format!("{} VCP code", mon_name(i)),
            None,
            None,
        ),
        SettingsHit::MonitorMinMinus(i) => (
            Role::Button,
            format!("{} decrease {}", mon_name(i), s.min_label),
            None,
            None,
        ),
        SettingsHit::MonitorMinPlus(i) => (
            Role::Button,
            format!("{} increase {}", mon_name(i), s.min_label),
            None,
            None,
        ),
        SettingsHit::MonitorMaxMinus(i) => (
            Role::Button,
            format!("{} decrease {}", mon_name(i), s.max_label),
            None,
            None,
        ),
        SettingsHit::MonitorMaxPlus(i) => (
            Role::Button,
            format!("{} increase {}", mon_name(i), s.max_label),
            None,
            None,
        ),
        SettingsHit::MonitorToggleHide(i) => {
            let on = mon_key(i)
                .map(|k| settings.hidden_displays.iter().any(|x| x == k))
                .unwrap_or(false);
            (
                Role::Switch,
                format!("{} {}", mon_name(i), s.hide_label),
                Some(on),
                None,
            )
        }
        SettingsHit::MonitorToggleDisableDdc(i) => {
            let on = mon_key(i)
                .map(|k| settings.disabled_ddc_displays.iter().any(|x| x == k))
                .unwrap_or(false);
            (
                Role::Switch,
                format!("{} {}", mon_name(i), s.ddc_off_label),
                Some(on),
                None,
            )
        }
        SettingsHit::MonitorToggleHdrSdr(i) => {
            let on = mon_key(i)
                .map(|k| settings.sdr_as_main_slider.iter().any(|x| x == k))
                .unwrap_or(false);
            (
                Role::Switch,
                format!("{} {}", mon_name(i), s.hdr_sdr_label),
                Some(on),
                None,
            )
        }
        SettingsHit::MonitorToggleGamma(i) => {
            let on = mon_key(i)
                .map(|k| settings.gamma_as_main_slider.iter().any(|x| x == k))
                .unwrap_or(false);
            (
                Role::Switch,
                format!("{} {}", mon_name(i), s.gamma_label),
                Some(on),
                None,
            )
        }
        SettingsHit::MonitorToggleExtendMin(i) => {
            let on = mon_key(i)
                .map(|k| settings.extend_minimum_displays.iter().any(|x| x == k))
                .unwrap_or(false);
            (
                Role::Switch,
                format!("{} {}", mon_name(i), s.extend_min_label),
                Some(on),
                None,
            )
        }
        SettingsHit::ToggleFeatureContrast => (
            Role::Switch,
            s.feat_contrast_title.to_string(),
            Some(settings.enable_contrast),
            None,
        ),
        SettingsHit::ToggleFeatureVolume => (
            Role::Switch,
            s.feat_volume_title.to_string(),
            Some(settings.enable_volume),
            None,
        ),
        SettingsHit::ToggleFeatureInput => (
            Role::Switch,
            s.feat_input_title.to_string(),
            Some(settings.enable_input_switch),
            None,
        ),
        SettingsHit::ToggleFeaturePower => (
            Role::Switch,
            s.feat_power_title.to_string(),
            Some(settings.enable_power),
            None,
        ),
        SettingsHit::TimeRuleTimeMinus(i) => (
            Role::Button,
            format!("Rule {} earlier time", i + 1),
            None,
            None,
        ),
        SettingsHit::TimeRuleTimePlus(i) => (
            Role::Button,
            format!("Rule {} later time", i + 1),
            None,
            None,
        ),
        SettingsHit::TimeRuleBrightMinus(i) => (
            Role::Button,
            format!("Rule {} decrease brightness", i + 1),
            None,
            None,
        ),
        SettingsHit::TimeRuleBrightPlus(i) => (
            Role::Button,
            format!("Rule {} increase brightness", i + 1),
            None,
            None,
        ),
        SettingsHit::TimeRuleCycleSun(i) => (
            Role::Button,
            format!("Rule {} solar trigger", i + 1),
            None,
            None,
        ),
        SettingsHit::TimeRuleToggle(i) => (
            Role::Switch,
            format!("Rule {} enabled", i + 1),
            settings.adjustment_times.get(i).map(|r| r.enabled),
            None,
        ),
        SettingsHit::TimeRuleRemove(i) => {
            (Role::Button, format!("Remove rule {}", i + 1), None, None)
        }
        SettingsHit::TimeRuleAdd => (Role::Button, s.add_rule_label.to_string(), None, None),
        SettingsHit::SunCalcLatMinus => (
            Role::Button,
            format!("Decrease {}", s.lat_label),
            None,
            None,
        ),
        SettingsHit::SunCalcLatPlus => (
            Role::Button,
            format!("Increase {}", s.lat_label),
            None,
            None,
        ),
        SettingsHit::SunCalcLonMinus => (
            Role::Button,
            format!("Decrease {}", s.lon_label),
            None,
            None,
        ),
        SettingsHit::SunCalcLonPlus => (
            Role::Button,
            format!("Increase {}", s.lon_label),
            None,
            None,
        ),
        SettingsHit::TimeSpeedCycle => (
            Role::Button,
            s.time_transition_label.to_string(),
            None,
            None,
        ),
        SettingsHit::TimeToggleAnimate => (
            Role::Switch,
            s.time_animate_label.to_string(),
            Some(settings.adjustment_time_animate),
            None,
        ),
        SettingsHit::TimeToggleWakeCatchup => (
            Role::Switch,
            s.time_wake_catchup_label.to_string(),
            Some(settings.check_time_at_startup_after_sleep),
            None,
        ),
        SettingsHit::TimePriorityCycle => (
            Role::Button,
            s.time_sensor_mode_label.to_string(),
            None,
            None,
        ),
        SettingsHit::HotkeyBadge(i) => {
            let name = settings
                .hotkeys
                .get(i)
                .map(|h| h.name.as_str())
                .unwrap_or("Hotkey");
            (
                Role::Button,
                format!("Record shortcut for {name}"),
                None,
                None,
            )
        }
        SettingsHit::HotkeyToggle(i) => (
            Role::Switch,
            format!("Enable hotkey {}", i + 1),
            settings.hotkeys.get(i).map(|h| h.enabled),
            None,
        ),
        SettingsHit::HotkeyCycleAction(i) => {
            (Role::Button, format!("Hotkey {} action", i + 1), None, None)
        }
        SettingsHit::HotkeyCycleTarget(i) => (
            Role::Button,
            format!("Hotkey {} target monitor", i + 1),
            None,
            None,
        ),
        SettingsHit::HotkeyPresetMinus(i) => (
            Role::Button,
            format!("Hotkey {} decrease preset", i + 1),
            None,
            None,
        ),
        SettingsHit::HotkeyPresetPlus(i) => (
            Role::Button,
            format!("Hotkey {} increase preset", i + 1),
            None,
            None,
        ),
        SettingsHit::HotkeyRemove(i) => {
            (Role::Button, format!("Remove hotkey {}", i + 1), None, None)
        }
        SettingsHit::HotkeyAdd => (Role::Button, s.add_hotkey_label.to_string(), None, None),
        SettingsHit::HotkeyStepMinus => (
            Role::Button,
            format!("Decrease {}", s.hotkey_step_label),
            None,
            None,
        ),
        SettingsHit::HotkeyStepPlus => (
            Role::Button,
            format!("Increase {}", s.hotkey_step_label),
            None,
            None,
        ),
        SettingsHit::ToggleHotkeysBreakLinked => (
            Role::Switch,
            s.hotkeys_break_linked_label.to_string(),
            Some(settings.hotkeys_break_linked_levels),
            None,
        ),
        SettingsHit::ToggleLightSensor => (
            Role::Switch,
            s.enable_sensor_label.to_string(),
            Some(settings.light_sensor.enabled),
            None,
        ),
        SettingsHit::SensorSourceWindows => (
            Role::Button,
            format!("{}: {}", s.sensor_source_label, s.sensor_windows_label),
            Some(settings.light_sensor.source != "fake"),
            None,
        ),
        SettingsHit::SensorSourceFake => (
            Role::Button,
            format!("{}: {}", s.sensor_source_label, s.sensor_fake_label),
            Some(settings.light_sensor.source == "fake"),
            None,
        ),
        SettingsHit::SensorMinLuxMinus => (
            Role::Button,
            format!("Decrease {}", s.min_lux_label),
            None,
            None,
        ),
        SettingsHit::SensorMinLuxPlus => (
            Role::Button,
            format!("Increase {}", s.min_lux_label),
            None,
            None,
        ),
        SettingsHit::SensorMaxLuxMinus => (
            Role::Button,
            format!("Decrease {}", s.max_lux_label),
            None,
            None,
        ),
        SettingsHit::SensorMaxLuxPlus => (
            Role::Button,
            format!("Increase {}", s.max_lux_label),
            None,
            None,
        ),
        SettingsHit::SensorMinBrightMinus => (
            Role::Button,
            format!("Decrease {}", s.min_bright_label),
            None,
            None,
        ),
        SettingsHit::SensorMinBrightPlus => (
            Role::Button,
            format!("Increase {}", s.min_bright_label),
            None,
            None,
        ),
        SettingsHit::SensorMaxBrightMinus => (
            Role::Button,
            format!("Decrease {}", s.max_bright_label),
            None,
            None,
        ),
        SettingsHit::SensorMaxBrightPlus => (
            Role::Button,
            format!("Increase {}", s.max_bright_label),
            None,
            None,
        ),
        SettingsHit::MonitorsRetry => (Role::Button, s.retry.to_string(), None, None),
        SettingsHit::MonitorsTroubleshootingLink => (
            Role::Link,
            s.troubleshooting_link_label.to_string(),
            None,
            None,
        ),
        SettingsHit::AboutGitHubLink => (
            Role::Link,
            "github.com/ID-VerNe/twinkle-tray-rs".to_string(),
            None,
            None,
        ),
        SettingsHit::AboutTroubleshootingLink => (
            Role::Link,
            s.troubleshooting_link_label.to_string(),
            None,
            None,
        ),
        SettingsHit::AboutShowIntro => (
            Role::Button,
            s.about_show_intro_label.to_string(),
            None,
            None,
        ),
        SettingsHit::CheckOrApplyUpdate => {
            (Role::Button, s.check_updates_label.to_string(), None, None)
        }
        SettingsHit::CloseButton => (Role::Button, s.close_label.to_string(), None, None),
    }
}

pub fn build_intro_tree_update(
    layout: &IntroLayout,
    strings: &PanelStrings,
    focused: IntroHit,
    dpi: f32,
) -> (TreeUpdate, HashMap<NodeId, IntroHit>) {
    let scale = (dpi.max(96.0) / 96.0) as f64;
    let mut nodes: Vec<(NodeId, Node)> = Vec::new();
    let mut root_children: Vec<NodeId> = Vec::new();
    let mut node_map: HashMap<NodeId, IntroHit> = HashMap::new();

    {
        let mut desc = Node::new(Role::Label);
        desc.set_label(format!(
            "{} {}",
            strings.intro_instructions, strings.intro_diagram_caption
        ));
        desc.set_bounds(dip_rect_to_physical(layout.instructions_rect, scale));
        nodes.push((INTRO_DESC_ID, desc));
        root_children.push(INTRO_DESC_ID);
    }

    for (hit, r, label) in [
        (
            IntroHit::OpenPanel,
            layout.open_panel_btn,
            strings.intro_open_panel_label.as_ref(),
        ),
        (
            IntroHit::Dismiss,
            layout.dismiss_btn,
            strings.intro_got_it_label.as_ref(),
        ),
    ] {
        let id = intro_hit_node_id(hit);
        let mut n = Node::new(Role::Button);
        n.set_label(label);
        n.set_bounds(dip_rect_to_physical(r, scale));
        n.add_action(Action::Click);
        n.add_action(Action::Focus);
        nodes.push((id, n));
        root_children.push(id);
        node_map.insert(id, hit);
    }

    let mut root = Node::new(Role::Window);
    root.set_label(strings.intro_title.as_ref());
    root.set_bounds(dip_rect_to_physical(
        D2D_RECT_F {
            left: 0.0,
            top: 0.0,
            right: layout.width,
            bottom: layout.height,
        },
        scale,
    ));
    root.set_children(root_children);
    nodes.push((INTRO_ROOT_ID, root));

    let focus_id = if focused != IntroHit::None {
        let cand = intro_hit_node_id(focused);
        if node_map.contains_key(&cand) {
            cand
        } else {
            INTRO_ROOT_ID
        }
    } else {
        INTRO_ROOT_ID
    };

    let update = TreeUpdate {
        nodes,
        tree: Some(Tree::new(INTRO_ROOT_ID)),
        focus: focus_id,
    };
    (update, node_map)
}

pub fn build_overlay_tree_update(
    monitors: &[MonitorInfo],
    settings: &AppSettings,
    width_dip: f32,
    height_dip: f32,
    dpi: f32,
) -> TreeUpdate {
    let scale = (dpi.max(96.0) / 96.0) as f64;
    let bounds = dip_rect_to_physical(
        D2D_RECT_F {
            left: 0.0,
            top: 0.0,
            right: width_dip,
            bottom: height_dip,
        },
        scale,
    );
    let summary = if monitors.is_empty() {
        "Brightness".to_string()
    } else {
        monitors
            .iter()
            .map(|m| format!("{}: {}%", display_name_for(m, settings), m.brightness))
            .collect::<Vec<_>>()
            .join(", ")
    };

    let mut status = Node::new(Role::Status);
    status.set_label(summary);
    status.set_live(Live::Polite);
    status.set_bounds(bounds);

    let mut root = Node::new(Role::Window);
    root.set_label("Brightness Overlay");
    root.set_bounds(bounds);
    root.set_children(vec![OVERLAY_STATUS_ID]);

    TreeUpdate {
        nodes: vec![(OVERLAY_STATUS_ID, status), (OVERLAY_ROOT_ID, root)],
        tree: Some(Tree::new(OVERLAY_ROOT_ID)),
        focus: OVERLAY_ROOT_ID,
    }
}

pub fn settings_tab_selected_fixup(update: &mut TreeUpdate, active_tab: SettingsTab) {
    let active_id = settings_hit_node_id(SettingsHit::Tab(active_tab));
    for (id, node) in &mut update.nodes {
        if node.role() == Role::Tab {
            node.set_selected(*id == active_id);
        }
    }
}

#[cfg(test)]
mod tests {
    use std::collections::HashSet;

    use super::*;
    use crate::renderer::{
        PanelLayout, SettingsLayout, PANEL_WIDTH_DIP, SETTINGS_HEIGHT_DIP, SETTINGS_WIDTH_DIP,
    };

    #[test]
    fn node_ids_are_deterministic_and_independent_of_vector_index() {
        let id_a = panel_hit_node_id(&PanelHit::BrightnessSlider("DISPLAY\\DEL001\\1".into()));
        let id_b = panel_hit_node_id(&PanelHit::BrightnessSlider("DISPLAY\\DEL001\\1".into()));
        let id_c = panel_hit_node_id(&PanelHit::BrightnessSlider("DISPLAY\\PHL002\\2".into()));
        assert_eq!(id_a, id_b);
        assert_ne!(id_a, id_c);
        assert_ne!(id_a, PANEL_ROOT_ID);
    }

    #[test]
    fn panel_tree_exposes_groups_sliders_switches_and_live_status() {
        let monitors = MonitorInfo::mock_monitors();
        let settings = AppSettings::default();
        let strings = PanelStrings::default();
        let layout = PanelLayout::compute_with_settings(
            PANEL_WIDTH_DIP,
            &monitors,
            &HashSet::new(),
            &settings,
        );
        let focus = PanelHit::BrightnessSlider(monitors[0].id.clone());
        let (update, map) = build_panel_tree_update(
            &layout,
            &monitors,
            &settings,
            WorkerStatus::Connecting,
            &focus,
            &strings,
            144.0,
        );
        assert_eq!(update.focus, panel_hit_node_id(&focus));
        assert_eq!(map.get(&update.focus), Some(&focus));

        let status = update
            .nodes
            .iter()
            .find(|(id, _)| *id == PANEL_STATUS_ID)
            .map(|(_, n)| n)
            .expect("worker status node");
        assert_eq!(status.role(), Role::Status);
        assert_eq!(status.live(), Some(Live::Polite));
        assert_eq!(status.label(), Some("Twinkle Tray · Connecting"));

        let slider = update
            .nodes
            .iter()
            .find(|(id, _)| *id == panel_hit_node_id(&focus))
            .map(|(_, n)| n)
            .expect("brightness slider node");
        assert_eq!(slider.role(), Role::Slider);
        assert_eq!(slider.numeric_value(), Some(monitors[0].brightness as f64));
        // Physical bounds scaled by 144/96 = 1.5x
        let bounds = slider.bounds().expect("slider bounds");
        assert!((bounds.x0 - layout.rows[0].brightness_slider.hit.left as f64 * 1.5).abs() < 0.01);
    }

    #[test]
    fn settings_tree_exposes_tablist_and_selected_tab_and_live_status() {
        let monitors = MonitorInfo::mock_monitors();
        let settings = AppSettings::default();
        let strings = PanelStrings::default();
        let layout = SettingsLayout::compute(
            SETTINGS_WIDTH_DIP,
            SETTINGS_HEIGHT_DIP,
            SettingsTab::Features,
            monitors.len(),
            0,
            0,
            &[],
            0.0,
            false,
            false,
        );
        let (mut update, map) = build_settings_tree_update(
            &layout,
            &settings,
            &monitors,
            SettingsHit::ToggleFeatureContrast,
            "Downloading v2.0... 42%",
            &strings,
            96.0,
        );
        settings_tab_selected_fixup(&mut update, SettingsTab::Features);

        assert_eq!(
            map.get(&update.focus),
            Some(&SettingsHit::ToggleFeatureContrast)
        );
        let features_tab_id = settings_hit_node_id(SettingsHit::Tab(SettingsTab::Features));
        let features_tab = update
            .nodes
            .iter()
            .find(|(id, _)| *id == features_tab_id)
            .map(|(_, n)| n)
            .expect("features tab node");
        assert_eq!(features_tab.role(), Role::Tab);
        assert_eq!(features_tab.is_selected(), Some(true));

        let status = update
            .nodes
            .iter()
            .find(|(id, _)| *id == SETTINGS_STATUS_ID)
            .map(|(_, n)| n)
            .expect("settings live status node");
        assert_eq!(status.live(), Some(Live::Polite));
        assert_eq!(status.label(), Some("Downloading v2.0... 42%"));
    }

    #[test]
    fn overlay_tree_exposes_polite_live_status() {
        let monitors = MonitorInfo::mock_monitors();
        let settings = AppSettings::default();
        let update = build_overlay_tree_update(&monitors, &settings, 216.0, 80.0, 96.0);
        let status = update
            .nodes
            .iter()
            .find(|(id, _)| *id == OVERLAY_STATUS_ID)
            .map(|(_, n)| n)
            .expect("overlay live status");
        assert_eq!(status.role(), Role::Status);
        assert_eq!(status.live(), Some(Live::Polite));
        assert!(status.label().unwrap_or_default().contains('%'));
    }

    #[test]
    fn intro_tree_exposes_title_description_and_action_buttons() {
        let strings = PanelStrings::default();
        let (w, h) = crate::renderer::intro_dimensions(1.0);
        let layout = IntroLayout::compute(w, h, 1.0, false);
        let (update, map) = build_intro_tree_update(&layout, &strings, IntroHit::Dismiss, 96.0);

        assert_eq!(map.get(&update.focus), Some(&IntroHit::Dismiss));
        let desc = update
            .nodes
            .iter()
            .find(|(id, _)| *id == INTRO_DESC_ID)
            .map(|(_, n)| n)
            .expect("intro description node");
        assert_eq!(desc.role(), Role::Label);
        let expected_desc = format!(
            "{} {}",
            strings.intro_instructions, strings.intro_diagram_caption
        );
        assert_eq!(desc.label(), Some(expected_desc.as_str()));

        let open_id = intro_hit_node_id(IntroHit::OpenPanel);
        let dismiss_id = intro_hit_node_id(IntroHit::Dismiss);
        for (id, expected_label) in [
            (open_id, strings.intro_open_panel_label.as_ref()),
            (dismiss_id, strings.intro_got_it_label.as_ref()),
        ] {
            let node = update
                .nodes
                .iter()
                .find(|(nid, _)| *nid == id)
                .map(|(_, n)| n)
                .expect("intro button node");
            assert_eq!(node.role(), Role::Button);
            assert_eq!(node.label(), Some(expected_label));
        }
    }

    #[test]
    fn panel_and_settings_expose_link_and_button_roles_for_empty_states_and_about() {
        let settings = AppSettings::default();
        let strings = PanelStrings::default();
        let mut incompatible = MonitorInfo::mock_monitors()[0].clone();
        incompatible.disabled = true;
        let monitors = vec![incompatible];

        let panel_layout = PanelLayout::compute_for_indices_with_options(
            PANEL_WIDTH_DIP,
            &monitors,
            &[0],
            &HashSet::new(),
            &settings,
            None,
            1.0,
            None,
            0.0,
            false,
        );
        let (panel_update, _) = build_panel_tree_update(
            &panel_layout,
            &monitors,
            &settings,
            WorkerStatus::Mock,
            &PanelHit::TroubleshootingLink,
            &strings,
            96.0,
        );
        let panel_link_id = panel_hit_node_id(&PanelHit::TroubleshootingLink);
        let panel_link = panel_update
            .nodes
            .iter()
            .find(|(id, _)| *id == panel_link_id)
            .map(|(_, n)| n)
            .expect("panel troubleshooting link");
        assert_eq!(panel_link.role(), Role::Link);

        let about_layout = SettingsLayout::compute_with_empty_reason(
            SETTINGS_WIDTH_DIP,
            SETTINGS_HEIGHT_DIP,
            SettingsTab::About,
            0,
            None,
            0,
            0,
            &[],
            0.0,
            false,
            false,
            1.0,
            false,
            false,
        );
        let (about_update, _) = build_settings_tree_update(
            &about_layout,
            &settings,
            &[],
            SettingsHit::AboutGitHubLink,
            "",
            &strings,
            96.0,
        );
        for (hit, role) in [
            (SettingsHit::AboutGitHubLink, Role::Link),
            (SettingsHit::AboutTroubleshootingLink, Role::Link),
            (SettingsHit::AboutShowIntro, Role::Button),
        ] {
            let id = settings_hit_node_id(hit);
            let node = about_update
                .nodes
                .iter()
                .find(|(nid, _)| *nid == id)
                .map(|(_, n)| n)
                .expect("about node");
            assert_eq!(node.role(), role);
        }
    }
}
