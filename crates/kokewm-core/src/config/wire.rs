// SPDX-License-Identifier: GPL-3.0-or-later
//! The file representation and the checks that need application semantics.
use super::*;
use garde::Validate;
use serde::Deserialize;

// Serde also accepts structs as positional sequences. TOML sections have named keys only.
pub(super) fn table<'de, D: serde::Deserializer<'de>, T: Deserialize<'de>>(
    d: D,
) -> Result<T, D::Error> {
    use serde::de::{MapAccess, Visitor, value::MapAccessDeserializer};
    use std::marker::PhantomData;

    struct Table<T>(PhantomData<T>);

    impl<'de, T: Deserialize<'de>> Visitor<'de> for Table<T> {
        type Value = T;

        fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
            f.write_str("a table")
        }

        fn visit_map<A: MapAccess<'de>>(self, map: A) -> Result<T, A::Error> {
            T::deserialize(MapAccessDeserializer::new(map))
        }
    }

    d.deserialize_map(Table(PhantomData))
}

pub(super) fn optional_table<'de, D: serde::Deserializer<'de>, T: Deserialize<'de>>(
    d: D,
) -> Result<Option<T>, D::Error> {
    table(d).map(Some)
}

pub(super) fn tables<'de, D: serde::Deserializer<'de>, T: Deserialize<'de>>(
    d: D,
) -> Result<Vec<T>, D::Error> {
    #[derive(Deserialize)]
    #[serde(transparent)]
    struct Row<T>(
        #[serde(deserialize_with = "table", bound(deserialize = "T: Deserialize<'de>"))] T,
    );
    Vec::<Row<T>>::deserialize(d).map(|rows| rows.into_iter().map(|row| row.0).collect())
}

/// kokeWM config.toml
#[derive(Default, Deserialize)]
#[cfg_attr(test, derive(schemars::JsonSchema), schemars(rename = "KokeConfig"))]
#[serde(default, deny_unknown_fields)]
pub(super) struct Settings {
    #[serde(deserialize_with = "table")]
    input: Input,
    #[serde(deserialize_with = "table")]
    bindings: bindings::Settings,
    #[serde(deserialize_with = "table")]
    global_shortcuts: global_shortcuts::Settings,
    /// `[[startup]]`: the commands started once the session serves, in this order.
    #[serde(deserialize_with = "tables")]
    startup: Vec<StartupCommand>,
    #[serde(deserialize_with = "table")]
    cursor: CursorConfig,
    #[serde(deserialize_with = "table")]
    icons: IconsConfig,
    #[serde(deserialize_with = "table")]
    scanout: ScanoutConfig,
    #[serde(deserialize_with = "table")]
    decoration: DecorationConfig,
    #[serde(deserialize_with = "table")]
    xwayland: XwaylandConfig,
    #[serde(deserialize_with = "table")]
    ime: ImeConfig,
    #[serde(deserialize_with = "table")]
    policy: PolicyConfig,
    #[serde(deserialize_with = "table")]
    selection: SelectionConfig,
    #[serde(deserialize_with = "table")]
    power: Power,
    #[serde(deserialize_with = "table")]
    lock: lock::Settings,
    #[serde(deserialize_with = "table")]
    session: SessionConfig,
    #[serde(deserialize_with = "table")]
    outputs: OutputsConfig,
    #[serde(deserialize_with = "table")]
    portal: PortalConfig,
    #[serde(deserialize_with = "table")]
    effects: effects::Settings,
    #[serde(deserialize_with = "table")]
    animations: animations::Settings,
    #[serde(deserialize_with = "table")]
    vrr: vrr::Settings,
    #[serde(deserialize_with = "table")]
    scheduler: SchedulerConfig,
    #[serde(deserialize_with = "table")]
    capture: capture::Settings,
    #[serde(deserialize_with = "table")]
    ui: UiConfig,
    #[serde(deserialize_with = "table")]
    agent: AgentConfig,
    #[serde(deserialize_with = "table")]
    lease: LeaseConfig,
    #[serde(deserialize_with = "table")]
    bell: BellConfig,
}

#[derive(Default, Deserialize)]
#[cfg_attr(test, derive(schemars::JsonSchema))]
#[serde(default, deny_unknown_fields)]
struct Input {
    #[serde(deserialize_with = "table")]
    gestures: gestures::Settings,
    #[serde(deserialize_with = "optional_table")]
    keyboard: Option<Keyboard>,
    #[serde(deserialize_with = "table")]
    pointer: PointerOptions,
    #[serde(deserialize_with = "table")]
    touchpad: TouchpadOptions,
    #[serde(deserialize_with = "table")]
    tablet: tablet::TabletConfig,
    #[serde(deserialize_with = "table")]
    touch: touch::Settings,
    /// Settings for some of the devices. The first entry that has a setting decides it.
    #[serde(deserialize_with = "tables")]
    device: Vec<device::DeviceRule>,
}

#[derive(Default, Deserialize)]
#[cfg_attr(test, derive(schemars::JsonSchema))]
#[serde(default, deny_unknown_fields)]
struct Keyboard {
    rules: String,
    model: String,
    layout: String,
    variant: String,
    options: String,
    #[serde(deserialize_with = "table")]
    repeat: Repeat,
}

#[derive(Deserialize, Validate)]
#[cfg_attr(test, derive(schemars::JsonSchema))]
#[serde(default, deny_unknown_fields)]
struct Repeat {
    #[garde(range(min = 1, max = 10000))]
    delay_ms: u64,
    /// Repeats per second. Zero disables repeat.
    #[garde(range(min = 0, max = 1000))]
    rate_hz: u32,
}

impl Default for Repeat {
    fn default() -> Self {
        let d = RepeatInfo::default();
        Self {
            delay_ms: d.delay.as_millis() as u64,
            rate_hz: d.rate_hz,
        }
    }
}

#[derive(Deserialize, Validate)]
#[cfg_attr(test, derive(schemars::JsonSchema))]
#[serde(default, deny_unknown_fields)]
#[garde(allow_unvalidated)]
struct Power {
    /// Seconds until the outputs turn off. Zero disables idle power-off.
    #[garde(range(min = 0, max = 86400))]
    dpms_timeout: u64,
    disable_on_fullscreen: bool,
    wake_on_input: bool,
    logind: Option<bool>,
}

impl Default for Power {
    fn default() -> Self {
        let d = PowerConfig::default();
        Self {
            dpms_timeout: d.dpms_timeout.unwrap_or_default().as_secs(),
            disable_on_fullscreen: d.disable_on_fullscreen,
            wake_on_input: d.wake_on_input,
            logind: d.logind,
        }
    }
}

pub(super) fn validate_section(
    prefix: &str,
    settings: &impl Validate<Context = ()>,
    problems: &mut Vec<Problem>,
) -> bool {
    let Err(report) = settings.validate() else {
        return true;
    };
    for (path, error) in report.into_inner() {
        problems.push(Problem {
            path: if path.is_empty() {
                prefix.to_owned()
            } else {
                format!("{prefix}.{path}")
            },
            message: error.to_string(),
        });
    }
    false
}

fn check_command(path: String, command: &[String], problems: &mut Vec<Problem>) {
    let message = match command.first() {
        None => "the command is empty",
        Some(program) if program.is_empty() => "the program is an empty string",
        _ if command.iter().any(|arg| arg.contains('\0')) => "an argument contains a NUL character",
        _ => return,
    };
    problems.push(Problem {
        path,
        message: message.into(),
    });
}

impl Settings {
    pub(super) fn into_config(self, problems: &mut Vec<Problem>) -> Config {
        if let Some(size) = self.cursor.size
            && !CursorConfig::SIZES.contains(&size)
        {
            problems.push(Problem {
                path: "cursor.size".into(),
                message: format!(
                    "{size} is out of range ({} to {})",
                    CursorConfig::SIZES.start(),
                    CursorConfig::SIZES.end()
                ),
            });
        }
        validate_section("power", &self.power, problems);
        validate_section("lock", &self.lock, problems);
        validate_section("outputs", &self.outputs, problems);
        validate_section("input.pointer", &self.input.pointer, problems);
        validate_section("input.touchpad", &self.input.touchpad, problems);
        validate_section("ui", &self.ui, problems);
        validate_section("agent.window", &self.agent.window, problems);
        validate_section("agent.desktop", &self.agent.desktop, problems);
        // Floating-point range comparisons alone do not reject NaN.
        if self.outputs.hdr_max_refresh_hz.is_nan() {
            problems.push(Problem {
                path: "outputs.hdr_max_refresh_hz".into(),
                message: "expected a finite number".into(),
            });
        }
        if let Some(name) = &self.cursor.theme
            && let Err(message) = cursor_theme_name(name.clone())
        {
            problems.push(Problem {
                path: "cursor.theme".into(),
                message,
            });
        }
        if self
            .icons
            .theme
            .as_deref()
            .is_some_and(|name| !crate::icons::valid_theme_name(name))
        {
            problems.push(Problem {
                path: "icons.theme".into(),
                message: "expected a theme name of 1 to 255 bytes without NUL or path components"
                    .into(),
            });
        }
        for (path, name) in [
            ("ui.font_sans", &self.ui.font_sans),
            ("ui.font_serif", &self.ui.font_serif),
            ("ui.font_mono", &self.ui.font_mono),
        ] {
            if name.as_deref().is_some_and(|name| name.contains('\0')) {
                problems.push(Problem {
                    path: path.into(),
                    message: "a NUL character cannot be used".into(),
                });
            }
        }
        for (index, entry) in self.startup.iter().enumerate() {
            check_command(
                format!("startup[{index}].command"),
                &entry.command,
                problems,
            );
        }
        check_command("ime.command".into(), &self.ime.command, problems);
        check_command("xwayland.command".into(), &self.xwayland.command, problems);
        if let Some(command) = &self.lock.command {
            check_command("lock.command".into(), command, problems);
        }
        if let Some(command) = &self.policy.host {
            check_command("policy.host".into(), command, problems);
        }
        if let Some(command) = &self.bell.command {
            check_command("bell.command".into(), command, problems);
        }
        if let Some(path) = &self.policy.path
            && (path.trim().is_empty() || path.contains('\0'))
        {
            problems.push(Problem {
                path: "policy.path".into(),
                message: "expected a nonblank directory path without NUL characters".into(),
            });
        }
        let input = self.input.into_config(problems);
        let bindings = self.bindings.into_config(problems);
        let mod_key = bindings.mod_setting.resolve(ModContext::Tty);
        Config {
            input,
            bindings,
            global_shortcuts: self.global_shortcuts.into_config(mod_key, problems),
            startup: self.startup,
            cursor: self.cursor,
            icons: self.icons,
            scanout: self.scanout,
            decoration: self.decoration,
            xwayland: self.xwayland,
            ime: self.ime,
            policy: self.policy,
            selection: self.selection,
            power: self.power.into(),
            lock: self.lock.into(),
            session: self.session,
            outputs: self.outputs,
            portal: self.portal,
            effects: self.effects.into_config(problems),
            animations: self.animations.into_config(problems),
            vrr: self.vrr.into_config(problems),
            scheduler: self.scheduler,
            capture: self.capture.into_config(problems),
            ui: self.ui,
            agent: self.agent,
            lease: self.lease,
            bell: self.bell,
        }
    }
}

impl From<Power> for PowerConfig {
    fn from(value: Power) -> Self {
        Self {
            dpms_timeout: (value.dpms_timeout != 0)
                .then(|| Duration::from_secs(value.dpms_timeout)),
            disable_on_fullscreen: value.disable_on_fullscreen,
            wake_on_input: value.wake_on_input,
            logind: value.logind,
        }
    }
}

impl Input {
    fn into_config(self, problems: &mut Vec<Problem>) -> InputConfig {
        self.tablet.validate(problems);
        for (index, rule) in self.device.iter().enumerate() {
            rule.check(index, problems);
        }
        let (touch, touch_gestures) = self.touch.into_config(problems);
        InputConfig {
            gestures: self.gestures.into_config(problems),
            pointer: self.pointer.or_defaults(),
            touchpad: self.touchpad,
            tablet: self.tablet,
            touch,
            touch_gestures,
            devices: self.device,
            keyboard: self
                .keyboard
                .map(|k| k.into_config(problems))
                .unwrap_or_default(),
        }
    }
}

impl Keyboard {
    fn into_config(self, problems: &mut Vec<Problem>) -> KeyboardConfig {
        let before = problems.len();
        validate_section("input.keyboard.repeat", &self.repeat, problems);
        for (field, value) in [
            ("rules", &self.rules),
            ("model", &self.model),
            ("layout", &self.layout),
            ("variant", &self.variant),
            ("options", &self.options),
        ] {
            if value.contains('\0') {
                problems.push(Problem {
                    path: format!("input.keyboard.{field}"),
                    message: "a NUL character cannot be used".into(),
                });
            }
        }
        let keyboard = KeyboardConfig {
            rules: self.rules,
            model: self.model,
            layout: self.layout,
            variant: self.variant,
            options: self.options,
            repeat: RepeatInfo {
                delay: Duration::from_millis(self.repeat.delay_ms),
                rate_hz: self.repeat.rate_hz,
            },
        };
        if problems.len() == before && !keyboard.compiles() {
            problems.push(Problem { path:"input.keyboard".into(), message: format!(
                "xkb cannot compile a keymap of rules {:?}, model {:?}, layout {:?}, variant {:?} and options {:?}",
                keyboard.rules, keyboard.model, keyboard.layout, keyboard.variant, keyboard.options
            )});
        }
        keyboard
    }
}
