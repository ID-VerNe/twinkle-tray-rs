# Accessibility & Localization Guide

Twinkle Tray RS is built for full keyboard operability, screen reader compatibility via Windows UI Automation, high-contrast and text-scaling readability, and localization across 38 languages including right-to-left (RTL) scripts.

## Keyboard Navigation

All interactive windows render a visible keyboard focus ring when navigated with the keyboard and synchronize focus with Windows UI Automation.

### Brightness Panel (`TwinkleTrayRs.Panel`)

| Key | Action |
| --- | --- |
| `Tab` / `Shift+Tab` | Move focus forward / backward through banner actions, monitor controls, and footer buttons |
| `Enter` / `Space` | Activate focused button, toggle switch, expand/collapse monitor features, or select input source |
| `Left` / `Down` | Decrease focused slider (Brightness, Contrast, Volume, or HDR SDR) by `scroll_amount` (default `2%`) |
| `Right` / `Up` | Increase focused slider by `scroll_amount` (default `2%`) |
| `Page Up` / `Page Down` | Increase / decrease focused slider by `10%` |
| `Home` / `End` | Jump focused slider to `0%` / `100%` |
| `Esc` | Two-step dismiss: closes an active footer tooltip first; pressing `Esc` again hides the brightness panel |

### Settings Window

| Key | Action |
| --- | --- |
| `Tab` / `Shift+Tab` | Move focus through sidebar tabs and controls on the active tab (auto-scrolls focused control into view) |
| `Up` / `Down` | When a sidebar tab is focused, switches to the previous/next tab; otherwise scrolls the tab content (`36 DIP` per press) |
| `Page Up` / `Page Down` | Scrolls the active tab content by `180 DIP` |
| `Enter` / `Space` | Activates the focused button, toggle, or selector |
| `Esc` | Cancels a pending reset confirmation, cancels active hotkey capture, or closes the Settings window |

### Hotkey Capture Mode

- Clicking or activating a hotkey badge in **Settings → Hotkeys** suspends registered global hotkeys and captures the next non-modifier key combination.
- Press `Esc` to cancel capture and restore the previous binding without changes.

### First-Run Intro Window

| Key | Action |
| --- | --- |
| `Tab` / `Shift+Tab` | Move focus between the **Open Panel** and **Got it / Dismiss** buttons |
| `Enter` / `Space` | Activate the focused button |
| `Esc` | Dismiss the intro window |

## Windows UI Automation (AccessKit)

`crates/tt-app/src/a11y_tree.rs` integrates **AccessKit** across all four windows (Panel, Settings, OSD Overlay, and First-Run Intro):

- **Structured Roles**: Exposes `Window`, `Group` (per monitor), `Slider` (with `0..=100` bounds, step `1.0`, and `SetValue`/`Increment`/`Decrement` actions), `Switch` (Power, Mute, Linked Levels, toggles), `TabList` / `Tab`, `Button`, `ListBoxOption` (language selector), `Link` (DDC/CI troubleshooting), and `Label`.
- **Live Regions**: Worker connection status in the panel footer and save/update/report messages in Settings are exposed as `Role::Status` with `Live::Polite`.
- **Re-entrancy-Safe Dispatch**: UIA activation (`WM_GETOBJECT`) uses `DeferredActivationHandler`, and incoming UIA actions are queued through a thread-safe `A11yActionQueue` so COM/UIA callbacks never re-entrantly borrow UI state.
- **Accessible Rename Dialog**: Renaming a monitor in **Settings → Monitors** opens a standard accessible dialog rather than an inaccessible inline overlay.

## Visual Accessibility

- **WCAG 2.2 AA Contrast**: `crates/tt-app/src/theme.rs` computes sRGB relative luminance and dynamically solves HSL lightness for Windows accent colors so text maintains at least `4.5:1` contrast and interactive controls maintain at least `3.0:1` contrast on both Dark and Light surfaces.
- **Windows High Contrast Mode**: Detects `SPI_GETHIGHCONTRAST` (`HCF_HIGHCONTRASTON`) and automatically switches to an opaque palette mapped directly from Windows `GetSysColor` tokens (`COLOR_WINDOW`, `COLOR_WINDOWTEXT`, `COLOR_HIGHLIGHT`, `COLOR_HIGHLIGHTTEXT`, `COLOR_BTNFACE`, `COLOR_BTNTEXT`, `COLOR_GRAYTEXT`, `COLOR_HOTLIGHT`).
- **Per-Monitor V2 DPI Scaling**: Registers `DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2` at process startup for crisp text and vector geometry on mixed-DPI displays.
- **Windows Text Scaling**: Reads `HKCU\Software\Microsoft\Accessibility\TextScaleFactor` (clamped to `1.0×`–`2.25×`, i.e., `100%`–`225%`) and scales typography and layout heights accordingly.
- **Non-Color Indicators & Minimum Targets**: Status indicators and toggles pair color with shape/text cues, and interactive controls adhere to accessible minimum hit target sizes (`>= 24 DIP`).

## Localization & RTL Mirroring (`tt-i18n`)

`crates/tt-i18n` embeds all **38** locale JSON files at compile time via `include_str!`, but only parses the active locale and the English (`en`) fallback into memory at runtime.

### Automatic Language Resolution

When `settings.language` is `"system"` (default):

1. Reads the user's preferred Windows UI languages (`detect_windows_languages`).
2. Matches exact codes, regional variants (e.g., `pt-BR`, `en-GB`), and Chinese script rules:
   - `zh`, `zh-CN`, `zh-SG`, `zh-Hans-*` → `zh_Hans` (简体中文)
   - `zh-TW`, `zh-HK`, `zh-MO`, `zh-Hant-*` → `zh-Hant` (繁體中文)
3. Falls back to base language code (e.g., `fr-CA` → `fr`) and finally `"en"`.
4. Any missing or empty translation key in the active locale automatically falls back to `"en"`.

### Right-to-Left (RTL) Support

When an RTL locale is active (`is_rtl()` recognizes `ar`, `he`, `fa`, `ckb`, and `ur`), the renderer mirrors horizontal layout coordinates, sidebar placement, text alignment, and control ordering across the Panel, Settings, and Intro windows.

### Bundled Locales (38)

| Code | Native Name | RTL |
| --- | --- | --- |
| `ar` | العربية | Yes |
| `az` | Azərbaycan dili | No |
| `bn` | বাংলা | No |
| `ckb` | کوردی (ناوەندی) | Yes |
| `cs` | Čeština | No |
| `de` | Deutsch | No |
| `el` | Ελληνικά | No |
| `en` | English | No |
| `en-GB` | English (UK) | No |
| `es` | Español | No |
| `fa` | پارسی | Yes |
| `fi` | Suomi | No |
| `fr` | Français | No |
| `he` | עברית | Yes |
| `hi` | हिंदी | No |
| `hr` | Hrvatski | No |
| `hu` | magyar | No |
| `id` | Indonesia | No |
| `it` | Italiano | No |
| `ja` | 日本語 | No |
| `ko` | 한국어 | No |
| `lt` | Lietuvių | No |
| `nb` | Norwegian Bokmål | No |
| `nl` | Nederlands | No |
| `pl` | Polski | No |
| `pt` | Português | No |
| `pt-BR` | Português (Brasil) | No |
| `ro` | Română | No |
| `ru` | Russian | No |
| `sk` | Slovenčina | No |
| `sv` | Svenska | No |
| `ta` | தமிழ் | No |
| `th` | ภาษาไทย | No |
| `tr` | Türkçe | No |
| `uk` | Українська | No |
| `vi` | Tiếng Việt | No |
| `zh_Hans` | 简体中文 | No |
| `zh-Hant` | 繁體中文 | No |
