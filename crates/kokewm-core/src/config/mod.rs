// SPDX-License-Identifier: GPL-3.0-or-later
//! kokeWM's configuration, `config.toml` (m2-plan 3.38, 4.9, appendix B): what it holds and
//! how a text becomes one (`parse`: every problem with its key path, unknown keys refused,
//! every range checked), how its file is read (`load`; `app::dirs` says where it is), how
//! its bindings become the Config tier of the binding table (`bindings`), the keys of the
//! applications' global shortcuts (`global_shortcuts`), and how its file is watched
//! (`watch`). `[vrr]` is `vrr`'s, `[capture]` is `capture`'s; `[scheduler]` says whether the
//! renders' starts are predicted (m5a-plan T2).
//!
//! A configuration is used whole or not at all: the app starts with the built-in defaults
//! when the file is bad, and keeps the current configuration when a reload is bad.

mod animations;
mod bell;
mod bindings;
mod capture;
mod device;
mod diagnostics;
mod effects;
pub(crate) mod gestures;
mod global_shortcuts;
mod load;
mod lock;
mod pattern;
#[cfg(test)]
mod schema_tests;
pub(crate) mod tablet;
pub(crate) mod touch;
mod vrr;
mod watch;
mod wire;

#[cfg(test)]
mod tests;

use std::fmt;
use std::ops::RangeInclusive;
use std::time::Duration;

use smithay::input::keyboard::{XkbConfig, xkb};

use crate::input::device::{PointerOptions, TouchpadOptions};
use crate::input::repeat::RepeatInfo;
pub(crate) use animations::{AnimationEffect, AnimationsConfig, Easing, Timing, WindowAnimation};
pub(crate) use bell::BellConfig;
pub(crate) use bindings::{BindingsConfig, ConfigBindings, ModContext, SwitcherKeys};
pub(crate) use capture::{
    CaptureConfig, IndicatorStyle, PolicyCursorCapture, WindowDecorationCapture,
};
pub(crate) use diagnostics::diagnose_outputs;
pub(crate) use effects::ClientBlurConfig;
pub(crate) use effects::{
    CubeConfig, Deform, EffectsConfig, Rgba8, SkydomeConfig, SnapPreviewConfig,
};
pub(crate) use global_shortcuts::{GlobalShortcutsConfig, ShortcutSetting};
pub(crate) use load::{CONFIG_FILE, LoadError, load};
pub(crate) use lock::LockConfig;
#[cfg(test)]
pub(crate) use pattern::NamePattern;
#[cfg(test)]
pub(crate) use vrr::VrrRule;
pub(crate) use vrr::{RuleVrr, VrrConfig, VrrImmediatePolicy, VrrPacingTuning};
pub(crate) use watch::{ConfigWatcher, Debounce};
use wire::validate_section;

/// A whole configuration (`config.toml`); [`Config::default`] is what kokeWM runs with
/// without one.
#[derive(Clone, Debug, Default, PartialEq)]
pub(crate) struct Config {
    pub(crate) input: InputConfig,
    pub(crate) bindings: BindingsConfig,
    /// `[global_shortcuts]`.
    pub(crate) global_shortcuts: GlobalShortcutsConfig,
    /// `[[startup]]`: the commands started once the session serves, in this order.
    pub(crate) startup: Vec<StartupCommand>,
    pub(crate) cursor: CursorConfig,
    pub(crate) icons: IconsConfig,
    /// `[scanout]`.
    pub(crate) scanout: ScanoutConfig,
    pub(crate) decoration: DecorationConfig,
    pub(crate) xwayland: XwaylandConfig,
    pub(crate) ime: ImeConfig,
    pub(crate) policy: PolicyConfig,
    pub(crate) selection: SelectionConfig,
    pub(crate) power: PowerConfig,
    /// `[lock]`.
    pub(crate) lock: LockConfig,
    pub(crate) session: SessionConfig,
    pub(crate) outputs: OutputsConfig,
    pub(crate) portal: PortalConfig,
    /// `[effects]`.
    pub(crate) effects: EffectsConfig,
    /// `[animations]`.
    pub(crate) animations: AnimationsConfig,
    /// `[vrr]`.
    pub(crate) vrr: VrrConfig,
    /// `[scheduler]`.
    pub(crate) scheduler: SchedulerConfig,
    /// `[capture]`.
    pub(crate) capture: CaptureConfig,
    /// `[ui]`.
    pub(crate) ui: UiConfig,
    /// `[agent]`.
    pub(crate) agent: AgentConfig,
    /// `[bell]`.
    pub(crate) bell: BellConfig,
    /// `[lease]`.
    pub(crate) lease: LeaseConfig,
}

/// `[lease]`: the monitors a client may drive itself (drm-lease-v1; ADR-044). A VR headset
/// needs no entry here.
#[derive(Clone, Debug, Default, PartialEq, Eq, serde::Deserialize)]
#[cfg_attr(test, derive(schemars::JsonSchema))]
#[serde(default, deny_unknown_fields)]
pub(crate) struct LeaseConfig {
    /// Connectors to offer besides the headsets', such as `"DP-3"`. They are not outputs of
    /// the desktop.
    pub(crate) connectors: Vec<String>,
}

/// `[agent]`: the programs that ask to see and operate windows for the user (kokectl agent).
#[derive(Copy, Clone, Debug, Default, PartialEq, Eq, serde::Deserialize)]
#[cfg_attr(test, derive(schemars::JsonSchema))]
#[serde(default, deny_unknown_fields)]
pub(crate) struct AgentConfig {
    /// Let agents connect. Each still asks for the window or desktop it wants, and the user
    /// answers on the screen.
    pub(crate) control: bool,
    /// Window grants default to 10 unused minutes, 30 away and no absolute limit.
    #[serde(deserialize_with = "wire::table")]
    pub(crate) window: AgentMinutes,
    /// Desktop grants default to 5 unused minutes, 10 away and a 30-minute limit.
    #[serde(deserialize_with = "wire::table")]
    pub(crate) desktop: AgentMinutes,
}

/// Per-scope overrides in minutes. Zero disables the away timeout or the renewable limit.
#[derive(Copy, Clone, Debug, Default, PartialEq, Eq, serde::Deserialize, garde::Validate)]
#[cfg_attr(test, derive(schemars::JsonSchema))]
#[serde(default, deny_unknown_fields)]
pub(crate) struct AgentMinutes {
    #[garde(range(min = 1, max = 120))]
    #[cfg_attr(test, schemars(range(min = 1, max = 120)))]
    pub(crate) unused_minutes: Option<u16>,
    #[garde(range(max = 480))]
    #[cfg_attr(test, schemars(range(min = 0, max = 480)))]
    pub(crate) away_minutes: Option<u16>,
    #[garde(range(max = 1440))]
    #[cfg_attr(test, schemars(range(min = 0, max = 1440)))]
    pub(crate) limit_minutes: Option<u16>,
}

/// `[ui]`: the decorations' fonts (m6-plan 3 の 37): the names the generic families map to
/// (`font_sans`, `font_serif`, `font_mono`), each 1 to 64 bytes. Without one, fontconfig
/// chooses.
#[derive(Clone, Debug, Default, PartialEq, Eq, serde::Deserialize, garde::Validate)]
#[cfg_attr(test, derive(schemars::JsonSchema))]
#[serde(default, deny_unknown_fields)]
#[garde(allow_unvalidated)]
pub(crate) struct UiConfig {
    /// `font_sans` (default fontconfig's): `sans-serif`.
    #[garde(length(bytes, min = 1, max = 64))]
    pub(crate) font_sans: Option<String>,
    /// `font_serif` (default fontconfig's): `serif`.
    #[garde(length(bytes, min = 1, max = 64))]
    pub(crate) font_serif: Option<String>,
    /// `font_mono` (default fontconfig's): `monospace`.
    #[garde(length(bytes, min = 1, max = 64))]
    pub(crate) font_mono: Option<String>,
}

impl UiConfig {
    /// The configured generic font families for the text renderer.
    pub(crate) fn families(&self) -> koke_text::Families {
        koke_text::Families {
            sans_serif: self.font_sans.clone(),
            serif: self.font_serif.clone(),
            monospace: self.font_mono.clone(),
        }
    }
}

/// `[scheduler]`: how the outputs' renders start (m5a-plan T2; ADR-006 decision 9).
#[derive(Copy, Clone, Debug, PartialEq, Eq, serde::Deserialize)]
#[cfg_attr(test, derive(schemars::JsonSchema))]
#[serde(default, deny_unknown_fields)]
pub(crate) struct SchedulerConfig {
    /// `predictive` (default true): a render starts as late as the estimate of its cost
    /// lets it make its vblank, rather than at once (`kokectl debug scheduler predictive`
    /// switches it until this changes).
    pub(crate) predictive: bool,
}

impl Default for SchedulerConfig {
    fn default() -> Self {
        Self { predictive: true }
    }
}

/// `[input]`.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct InputConfig {
    pub(crate) gestures: gestures::Gestures,
    pub(crate) keyboard: KeyboardConfig,
    pub(crate) pointer: PointerOptions,
    pub(crate) touchpad: TouchpadOptions,
    pub(crate) tablet: tablet::TabletConfig,
    pub(crate) touch: touch::TouchConfig,
    pub(crate) touch_gestures: gestures::ScreenGestures,
    /// `[[input.device]]`, in the file's order.
    pub(crate) devices: Vec<device::DeviceRule>,
}

impl Default for InputConfig {
    fn default() -> Self {
        Self {
            gestures: gestures::Gestures::default(),
            keyboard: KeyboardConfig::default(),
            pointer: PointerOptions::default().or_defaults(),
            touchpad: TouchpadOptions::default(),
            tablet: tablet::TabletConfig::default(),
            touch: touch::TouchConfig::default(),
            touch_gestures: gestures::ScreenGestures::default(),
            devices: Vec::new(),
        }
    }
}

/// `[input.keyboard]`: the xkb names of the keymap (empty: xkbcommon's default, which
/// `XKB_DEFAULT_*` may set) and the key repeat.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct KeyboardConfig {
    pub(crate) rules: String,
    pub(crate) model: String,
    pub(crate) layout: String,
    pub(crate) variant: String,
    pub(crate) options: String,
    /// `repeat = { delay_ms, rate_hz }`: 1 to 10000 ms, and 0 (no repeat) to 1000 Hz.
    pub(crate) repeat: RepeatInfo,
}

impl KeyboardConfig {
    /// The keymap's names, as the seat's keyboard takes them.
    pub(crate) fn xkb(&self) -> XkbConfig<'_> {
        XkbConfig {
            rules: &self.rules,
            model: &self.model,
            layout: &self.layout,
            variant: &self.variant,
            options: (!self.options.is_empty()).then(|| self.options.clone()),
        }
    }

    /// Whether xkbcommon compiles a keymap from these names (with `XKB_DEFAULT_*` for the
    /// empty ones, as the seat's keyboard does).
    fn compiles(&self) -> bool {
        let names = self.xkb();
        let context = xkb::Context::new(xkb::CONTEXT_NO_FLAGS);
        xkb::Keymap::new_from_names(
            &context,
            names.rules,
            names.model,
            names.layout,
            names.variant,
            names.options,
            xkb::KEYMAP_COMPILE_NO_FLAGS,
        )
        .is_some()
    }
}

/// One `[[startup]]` command.
#[derive(Clone, Debug, PartialEq, Eq, serde::Deserialize)]
#[cfg_attr(test, derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub(crate) struct StartupCommand {
    /// The argument vector (not a shell line).
    #[cfg_attr(test, schemars(length(min = 1)))]
    pub(crate) command: Vec<String>,
    #[serde(default)]
    pub(crate) restart: StartupRestart,
}

/// `restart` of a `[[startup]]` command.
#[derive(Copy, Clone, Debug, Default, PartialEq, Eq, serde::Deserialize)]
#[cfg_attr(test, derive(schemars::JsonSchema))]
#[serde(field_identifier, rename_all = "kebab-case")]
pub(crate) enum StartupRestart {
    #[default]
    Never,
    /// When it exits unsuccessfully (by the supervisor's limits).
    OnFailure,
}

/// `[cursor]`: the xcursor theme and size, also given to the clients, and whether the
/// cursor may show on a cursor plane. What it does not give of the theme and size comes from
/// kokeWM's environment (`app::cursor`: `XCURSOR_THEME` and `XCURSOR_SIZE`, else `default`
/// and 24).
#[derive(Clone, Debug, PartialEq, Eq, serde::Deserialize)]
#[cfg_attr(test, derive(schemars::JsonSchema))]
#[serde(default, deny_unknown_fields)]
pub(crate) struct CursorConfig {
    /// A theme name (not a path).
    #[cfg_attr(test, schemars(extend("pattern" = r"^[^/\u0000]+$")))]
    pub(crate) theme: Option<String>,
    /// [`CursorConfig::SIZES`] logical pixels.
    #[cfg_attr(test,schemars(range(min=*CursorConfig::SIZES.start(),max=*CursorConfig::SIZES.end())))]
    pub(crate) size: Option<u32>,
    /// `plane`: the cursor is offered to its output's cursor plane where the plane policy
    /// lets it (m5a-plan 3 の 4; on by default). Off, it is always composited.
    pub(crate) plane: bool,
    /// `hdr_plane`: opt-in HDR10 hardware cursor plane with PQ/BT.2020 pre-encoded pixels
    /// for binary-alpha cursors on a verified cursor plane (off by default).
    pub(crate) hdr_plane: bool,
}

impl Default for CursorConfig {
    fn default() -> Self {
        Self {
            theme: None,
            size: None,
            plane: true,
            hdr_plane: false,
        }
    }
}

/// `[icons]`: the application icon theme, with hicolor as the fallback.
#[derive(Clone, Debug, Default, PartialEq, Eq, serde::Deserialize)]
#[cfg_attr(test, derive(schemars::JsonSchema))]
#[serde(default, deny_unknown_fields)]
pub(crate) struct IconsConfig {
    /// The Freedesktop theme's directory name. Unset starts the search at hicolor.
    #[cfg_attr(test, schemars(length(min = 1, max = 255)))]
    pub(crate) theme: Option<String>,
}

/// `[scanout]`: whether client buffers may be scanned out directly (m5a-plan 3 の 4; both on
/// by default).
#[derive(Copy, Clone, Debug, PartialEq, Eq, serde::Deserialize)]
#[cfg_attr(test, derive(schemars::JsonSchema))]
#[serde(default, deny_unknown_fields)]
pub(crate) struct ScanoutConfig {
    /// `direct`: a client buffer may be scanned out on any plane; off, every frame is
    /// composited (its cursor aside).
    pub(crate) direct: bool,
    /// `overlay`: a window's video may be scanned out on an overlay plane (m5a-plan 12 の 8).
    pub(crate) overlay: bool,
    /// `rgb10`: opt-in 10-bit SDR RGB direct scanout on 10-bit SDR outputs (off by default).
    pub(crate) rgb10: bool,
    /// `hdr10`: trust the client's MaxCLL or mastering peak for PQ/BT.2020 scanout.
    /// Values above the declared peak bypass the compositor's clamp. Off by default.
    pub(crate) hdr10: bool,
}

impl Default for ScanoutConfig {
    fn default() -> Self {
        Self {
            direct: true,
            overlay: true,
            rgb10: false,
            hdr10: false,
        }
    }
}

/// `[decoration]`.
#[derive(Clone, Debug, Default, PartialEq, Eq, serde::Deserialize)]
#[cfg_attr(test, derive(schemars::JsonSchema))]
#[serde(default, deny_unknown_fields)]
pub(crate) struct DecorationConfig {
    /// Who decorates a window whose client states no preference and whose policy chose
    /// nothing (decision 5).
    pub(crate) preferred: DecorationMode,
    /// `force`: `preferred` wins over the client's wish and the policy's choice, for the
    /// clients that speak a decoration protocol (xdg-decoration or KDE's).
    pub(crate) force: bool,
}

/// Who draws a window's decorations.
#[derive(Copy, Clone, Debug, Default, PartialEq, Eq, serde::Deserialize)]
#[cfg_attr(test, derive(schemars::JsonSchema))]
#[serde(field_identifier, rename_all = "kebab-case")]
pub(crate) enum DecorationMode {
    #[default]
    Client,
    Server,
}

/// `[xwayland]`: X11 clients through xwayland-satellite.
#[derive(Clone, Debug, PartialEq, Eq, serde::Deserialize)]
#[cfg_attr(test, derive(schemars::JsonSchema))]
#[serde(default, deny_unknown_fields)]
pub(crate) struct XwaylandConfig {
    pub(crate) enabled: bool,
    #[cfg_attr(test, schemars(length(min = 1)))]
    pub(crate) command: Vec<String>,
}

impl Default for XwaylandConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            command: vec!["xwayland-satellite".into()],
        }
    }
}

/// `[ime]`: the input method kokeWM starts with its privileges.
#[derive(Clone, Debug, PartialEq, Eq, serde::Deserialize)]
#[cfg_attr(test, derive(schemars::JsonSchema))]
#[serde(default, deny_unknown_fields)]
pub(crate) struct ImeConfig {
    pub(crate) enabled: bool,
    #[cfg_attr(test, schemars(length(min = 1)))]
    pub(crate) command: Vec<String>,
}

impl Default for ImeConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            command: vec!["fcitx5".into()],
        }
    }
}

/// `[policy]` (m3-plan 4.5, H5): which policy the session runs, and how its source is built.
#[derive(Clone, Debug, PartialEq, Eq, serde::Deserialize)]
#[cfg_attr(test, derive(schemars::JsonSchema))]
#[serde(default, deny_unknown_fields)]
pub(crate) struct PolicyConfig {
    /// `host`: the policy process to start instead of an installed kokeWM's (a development
    /// build), told the same places.
    #[cfg_attr(test, schemars(length(min = 1)))]
    pub(crate) host: Option<Vec<String>>,
    /// `source`; unset, the build decides (`app::policy_host`): an installed kokeWM's, or a
    /// `host`'s, is [`PolicySource::Directory`], else [`PolicySource::Off`].
    pub(crate) source: Option<PolicySource>,
    /// Source directory for `source = "policy"`, absolute or relative to the configuration
    /// directory. No shell expansion. Omit to use `policy/` and allow automatic setup.
    // Match Rust's trim(): ECMAScript \s excludes U+0085 and includes U+FEFF.
    #[cfg_attr(test, schemars(extend("pattern" = r"^[\s\u0085]*([^\s\u0085\u0000]|\uFEFF)[^\u0000]*$")))]
    pub(crate) path: Option<String>,
    /// `watch`: the source is built again at each save (by default).
    pub(crate) watch: bool,
    /// `notify`: each problem of the source is a desktop notification too (decision 9: off by
    /// default).
    pub(crate) notify: bool,
}

impl Default for PolicyConfig {
    fn default() -> Self {
        Self {
            host: None,
            source: None,
            path: None,
            watch: true,
            notify: false,
        }
    }
}

/// `[policy] source`: what policy the session runs.
#[derive(Copy, Clone, Debug, PartialEq, Eq, serde::Deserialize)]
#[cfg_attr(test, derive(schemars::JsonSchema))]
#[serde(field_identifier, rename_all = "kebab-case")]
pub(crate) enum PolicySource {
    /// `"policy"`: the policy host builds the C# source in the configured directory.
    #[serde(rename = "policy")]
    Directory,
    /// `"builtin"`: the default policy built into the host, without building any source.
    Builtin,
    /// `"none"`: no policy process; FloatingPolicy decides.
    #[serde(rename = "none")]
    Off,
}

/// `[selection]`.
#[derive(Clone, Debug, Default, PartialEq, Eq, serde::Deserialize)]
#[cfg_attr(test, derive(schemars::JsonSchema))]
#[serde(default, deny_unknown_fields)]
pub(crate) struct SelectionConfig {
    /// Offer the primary selection (decision 4: off).
    pub(crate) primary: bool,
}

/// `[power]`: the built-in DPMS.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct PowerConfig {
    /// `dpms_timeout` (seconds, 0 to 86400): idle time until the outputs are powered off;
    /// `None` (0) never.
    pub(crate) dpms_timeout: Option<Duration>,
    /// No power-off while a fullscreen window is shown.
    pub(crate) disable_on_fullscreen: bool,
    /// Input powers the outputs on again.
    pub(crate) wake_on_input: bool,
    /// `logind`: hold logind's delay inhibitor, power the outputs off before the machine
    /// sleeps (m3-plan R3; `app::sleep`) and follow the session's lock there; `None` leaves it to the session (`app::portal`: on
    /// in a TTY session, off nested). Only the start's value counts.
    pub(crate) logind: Option<bool>,
}

impl Default for PowerConfig {
    fn default() -> Self {
        Self {
            dpms_timeout: Some(Duration::from_secs(2700)),
            disable_on_fullscreen: true,
            wake_on_input: true,
            logind: None,
        }
    }
}

/// `[session]`.
#[derive(Clone, Debug, PartialEq, Eq, serde::Deserialize)]
#[cfg_attr(test, derive(schemars::JsonSchema))]
#[serde(default, deny_unknown_fields)]
pub(crate) struct SessionConfig {
    /// Remember where the windows of the applications that ask for it are
    /// (xdg-session-management), and put them back when the application or the session starts
    /// again (ADR-038).
    pub(crate) restore: bool,
    /// Import the session's environment into systemd and D-Bus and bring up
    /// `graphical-session.target` (m2-plan 3.37, fix 4); `None` leaves it to the session
    /// (`app::runtime`: on in a TTY session, off nested and headless). Only the start's
    /// value counts.
    pub(crate) import_environment: Option<bool>,
}

impl Default for SessionConfig {
    fn default() -> Self {
        Self {
            restore: true,
            import_environment: None,
        }
    }
}

/// `[portal]`: the D-Bus faces for the desktop portal (m3-plan 3 の 17, 4.4).
#[derive(Clone, Debug, Default, PartialEq, Eq, serde::Deserialize)]
#[cfg_attr(test, derive(schemars::JsonSchema))]
#[serde(default, deny_unknown_fields)]
pub(crate) struct PortalConfig {
    /// `mutter`: publish koke-dbus's faces: the Mutter-compatible ones that
    /// xdg-desktop-portal-gnome uses, and those programs hold the idleness back through
    /// (`org.freedesktop.ScreenSaver`, `org.freedesktop.PowerManagement`); `None` leaves it to
    /// the session (`app::portal`: on in a TTY session, off nested).
    pub(crate) mutter: Option<bool>,
}

/// `[outputs]`: the rules every configuration of the outputs keeps (m2-plan 3.24), whatever
/// KMS would take. What each monitor is driven as is `outputs.toml`'s.
#[derive(Clone, Debug, PartialEq, serde::Deserialize, garde::Validate)]
#[cfg_attr(test, derive(schemars::JsonSchema))]
#[serde(default, deny_unknown_fields)]
#[garde(allow_unvalidated)]
pub(crate) struct OutputsConfig {
    /// `hdr_max_refresh_hz` (1 to 1000): the fastest refresh HDR is driven at. i915 drives
    /// DP-2's HDR above 60 Hz at a lower depth, which its TEST_ONLY lets through (DSC, M5).
    #[garde(range(min = 1.0, max = 1000.0))]
    pub(crate) hdr_max_refresh_hz: f64,
    /// Turn the laptop's own panel off while its lid is closed and another output shows the
    /// desktop.
    pub(crate) panel_off_when_lid_closed: bool,
}

impl Default for OutputsConfig {
    fn default() -> Self {
        Self {
            hdr_max_refresh_hz: 60.0,
            panel_off_when_lid_closed: false,
        }
    }
}

/// One thing wrong in a configuration.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Problem {
    /// Where: the key path, such as `power.dpms_timeout`, `bindings."Mod+Q"` or
    /// `startup[1].command`.
    pub(crate) path: String,
    pub(crate) message: String,
}

impl fmt::Display for Problem {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}: {}", self.path, self.message)
    }
}

/// A configuration that cannot be used.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub(crate) enum ConfigError {
    /// The text is not TOML.
    #[error("line {line}, column {column}: {message}")]
    Syntax {
        line: usize,
        column: usize,
        message: String,
    },
    /// TOML with keys or values that kokeWM does not take: every one of them, by key path.
    #[error("{} problem{}: {}", .0.len(), if .0.len() == 1 { "" } else { "s" }, joined(.0))]
    Invalid(Vec<Problem>),
}

impl ConfigError {
    /// One line per problem.
    pub(crate) fn lines(&self) -> Vec<String> {
        match self {
            Self::Syntax { .. } => vec![self.to_string()],
            Self::Invalid(problems) => problems.iter().map(Problem::to_string).collect(),
        }
    }
}

fn joined(problems: &[Problem]) -> String {
    problems
        .iter()
        .map(Problem::to_string)
        .collect::<Vec<_>>()
        .join("; ")
}

/// Reads a complete `config.toml` or reports the syntax error or detected problems in key order.
pub(crate) fn parse(text: &str) -> Result<Config, ConfigError> {
    let mut problems = Vec::new();
    match toml::from_str::<wire::Settings>(text) {
        Ok(settings) => {
            let config = settings.into_config(&mut problems);
            if problems.is_empty() {
                return Ok(config);
            }
        }
        Err(error) => problems = diagnostics::diagnose_config(text, error)?,
    }
    problems.sort_by(|a, b| a.path.cmp(&b.path));
    problems.dedup_by(|a, b| a.path == b.path);
    Err(ConfigError::Invalid(problems))
}

fn syntax_error(text: &str, e: &toml::de::Error) -> ConfigError {
    let at = e.span().map_or(0, |span| span.start).min(text.len());
    let before = text.get(..at).unwrap_or(text);
    let line_start = before.rfind('\n').map_or(0, |i| i + 1);
    ConfigError::Syntax {
        line: before.matches('\n').count() + 1,
        column: before[line_start..].chars().count() + 1,
        message: e.message().trim_end().to_owned(),
    }
}

impl CursorConfig {
    /// Logical cursor sizes accepted by both file and live settings.
    pub(crate) const SIZES: RangeInclusive<u32> = 8..=256;
}

/// Checks a theme name before passing it to the cursor loader.
pub(crate) fn cursor_theme_name(name: String) -> Result<String, String> {
    if name.contains('\0') {
        Err("a NUL character cannot be used".into())
    } else if name.is_empty() {
        Err("the theme name is empty".into())
    } else if name.contains('/') {
        Err(format!("{name:?} is a path, not a theme name"))
    } else {
        Ok(name)
    }
}
