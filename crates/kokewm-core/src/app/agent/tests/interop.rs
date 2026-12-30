// SPDX-License-Identifier: GPL-3.0-or-later
//! The C# SDK and kokectl, as built, against the State behind its real agent socket. Each asks
//! once for viewing and control, clicks, turns the wheel and returns both. Each also gives
//! itself a name, falls back to the user's seat and reads why the user ended its grant.
//! A fixture stands for the outputs and fakes what is drawn, so nothing here needs a GPU, a
//! desktop or this process's environment.
//!
//! Ignored because both clients are built outside of this crate: `scripts/check-cs.sh` runs
//! them. By hand, from the repository's root: `cargo build -p kokectl`, then this crate's tests
//! `interop` with `--ignored`.
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::{Mutex, PoisonError};

use calloop::EventLoop;
use wayland_client::protocol::wl_pointer::Axis;

use super::*;
use crate::app::agent_transport::AgentServer;
use crate::app::deferred::AppData;
use crate::testkit::client::SeatEvent;
use crate::testkit::fixture::Fixture;
use crate::testkit::input_codes::BTN_LEFT;

/// A first `dotnet build` is slow.
const PATIENCE: Duration = Duration::from_secs(60);
const PUMP: Duration = Duration::from_millis(5);
/// Two programs built at once would write the same files of the SDK.
static SDK: Mutex<()> = Mutex::new(());

impl AppData for Fixture {
    fn state_mut(&mut self) -> &mut State {
        Fixture::state_mut(self)
    }
}

fn repository() -> PathBuf {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    root.canonicalize().unwrap()
}

/// Shows the panels there are, and answers a request that is on every output with Allow.
fn present_and_allow(f: &mut Fixture, frame: &mut u64) -> bool {
    let outputs = f.output_ids();
    let s = f.state_mut();
    s.agent_tick();
    for id in outputs {
        if !s.agent_panels(id).is_empty() {
            *frame += 1;
            s.agent_submitted(id, FrameId(*frame));
            s.agent_shown(id, FrameId(*frame));
        }
    }
    if s.agent.pending.is_some() {
        s.agent_decide(s.agent_revision(), Decision::Allow);
        return s.agent.pending.is_none();
    }
    false
}

/// Runs the client `client` makes of a private directory and a window's identifier, which must
/// succeed and leave neither a grant nor a connection. `user` sees what the window's app got
/// since the last call. Returns the events and the number of approvals.
fn serve(
    client: impl FnOnce(&Path, &str) -> Command,
    mut user: impl FnMut(&mut State, &[SeatEvent]),
) -> (Vec<SeatEvent>, usize) {
    let dir = tempfile::tempdir_in(repository().join("target")).unwrap();
    let mut f = Fixture::new().unwrap();
    let mut app = f.connect().unwrap();
    f.map_toplevel(&mut app).unwrap();
    let s = f.state_mut();
    s.publish_toplevels();
    let list = s.toplevel_list();
    let window = list.identifier(list.list()[0].id).to_owned();

    let mut events: EventLoop<'static, Fixture> = EventLoop::try_new().unwrap();
    let mut server = AgentServer::private();
    server
        .open(&events.handle(), &dir.path().join("k.sock"))
        .unwrap();
    let mut child = client(dir.path(), &window)
        .current_dir(dir.path())
        .env("KOKEWM_SOCKET", dir.path().join("k.sock"))
        .env("XDG_RUNTIME_DIR", dir.path())
        .env_remove("WAYLAND_DISPLAY")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();

    let start = f.state().clock.now();
    let (mut frame, mut seen) = (0, Vec::new());
    let mut approvals = 0;
    let mut late = false;
    while !late && (child.try_wait().unwrap().is_none() || !f.state().agent.peers.is_empty()) {
        events.dispatch(Some(PUMP), &mut f).unwrap();
        approvals += usize::from(present_and_allow(&mut f, &mut frame));
        v2::draw_windows(&mut f);
        f.state_mut().refresh_published();
        f.roundtrip(&mut app).unwrap();
        let new = app.take_seat_events();
        user(f.state_mut(), &new);
        seen.extend(new);
        late = f.state().clock.now().saturating_duration_since(start) > PATIENCE;
    }
    if late {
        let _ = child.kill();
    }
    server.close(&events.handle());
    let output = child.wait_with_output().unwrap();
    assert!(!late && output.status.success(), "late: {late}, {output:?}");
    assert!(f.state().agent.active.is_empty());
    (seen, approvals)
}

fn clicks(seen: &[SeatEvent]) -> Vec<(u32, bool)> {
    seen.iter()
        .filter_map(|e| match *e {
            SeatEvent::Button { button, pressed } => Some((button, pressed)),
            _ => None,
        })
        .collect()
}

const CLICK: [(u32, bool); 2] = [(BTN_LEFT, true), (BTN_LEFT, false)];

/// `client` clicks once and turns the wheel by two notches, while `watch` looks on.
fn clicks_and_scrolls_once(
    client: impl FnOnce(&Path, &str) -> Command,
    mut watch: impl FnMut(&State),
) {
    let (seen, approvals) = serve(client, |s, _| watch(s));
    assert_eq!(approvals, 1, "one approval for viewing and control");
    assert_eq!(clicks(&seen), CLICK);
    let notch = SeatEvent::AxisDiscrete(Axis::VerticalScroll, 1);
    assert_eq!(seen.iter().filter(|e| **e == notch).count(), 2, "{seen:?}");
}

/// `client` calls itself "Test agent" and asks for a separate seat, which this app does not
/// take. The user takes the window back once it was clicked, and it is not clicked again.
fn falls_back_and_loses_its_grant(client: impl FnOnce(&Path, &str) -> Command) {
    let mut named = false;
    let (seen, _) = serve(client, |s, new| {
        named |= (s.agent_panel().agents.values())
            .any(|agent| agent.name.as_ref().map(AgentName::as_str) == Some("Test agent"));
        if clicks(new).contains(&CLICK[1]) {
            let grant = *s.agent.active.keys().next().unwrap();
            s.agent_decide(s.agent_revision(), Decision::Take(grant));
        }
    });
    assert!(named, "the panel has the name");
    assert_eq!(clicks(&seen), CLICK);
}

/// `dotnet run` of `program`, whose arguments are the window's identifier.
fn sdk_program(program: &str, dir: &Path, window: &str) -> Command {
    let sdk = repository().join("sdk/Koke.Agent.Sdk/Koke.Agent.Sdk.csproj");
    let project = format!(
        r#"<Project Sdk="Microsoft.NET.Sdk">
  <PropertyGroup>
    <OutputType>Exe</OutputType>
    <TargetFramework>net11.0</TargetFramework>
    <ImplicitUsings>enable</ImplicitUsings>
  </PropertyGroup>
  <ItemGroup><ProjectReference Include="{}" /></ItemGroup>
</Project>"#,
        sdk.display()
    );
    std::fs::write(dir.join("Agent.csproj"), project).unwrap();
    std::fs::write(dir.join("Program.cs"), program).unwrap();
    let mut run = Command::new("dotnet");
    run.args(["run", "--project", "Agent.csproj", "--", window])
        .env("DOTNET_CLI_TELEMETRY_OPTOUT", "1")
        .env("MSBUILDDISABLENODEREUSE", "1");
    run
}

/// `script`, whose arguments are kokectl and the window's identifier.
fn kokectl_script(script: &str, window: &str) -> Command {
    // Beside target/PROFILE/deps, where this test is.
    let test = std::env::current_exe().unwrap();
    let kokectl = test.ancestors().nth(2).unwrap().join("kokectl");
    assert!(kokectl.exists(), "cargo build -p kokectl comes first");
    let mut run = Command::new("sh");
    run.args(["-c", script, "sh"]).arg(&kokectl).arg(window);
    run
}

#[test]
#[ignore = "builds and runs the C# SDK"]
fn the_sdk_uses_a_window_once_allowed() {
    const PROGRAM: &str = r#"
using Koke.Agent;
await using var agent = await KokeAgent.ConnectAsync(AgentEndpoint.Host());
var (screen, input) = await agent.RequestScreenAndInputAsync(AgentTarget.Window(args[0]));
var grants = (await agent.GetStatusAsync()).Grants;
if (grants.Count != 2 || grants.Any(g => g.EndsBy != GrantDeadline.Unused)) return 5;
if (screen.Number == input.Number) return 6;
await screen.ObserveAsync();
await screen.DisposeAsync();
await using (input)
{
    if (input is not { Seat: SeatMode.Existing, SeatFallback: false }) return 2;
    await input.ClickAsync(new LogicalPoint(5, 5));
    await input.ScrollNotchesAsync(0, 1);
    await input.ScrollNotchesAtAsync(new LogicalPoint(6, 6), 0, 1);
    if ((await agent.GetStatusAsync()).Grants.Count != 1) return 3;
}
return (await agent.GetStatusAsync()).Grants.Count == 0 ? 0 : 4;
"#;
    let _alone = SDK.lock().unwrap_or_else(PoisonError::into_inner);
    clicks_and_scrolls_once(|dir, window| sdk_program(PROGRAM, dir, window), |_| ());
}

#[test]
#[ignore = "builds and runs the C# SDK"]
fn the_sdk_tells_its_name_its_seat_and_why_its_grant_ended() {
    const PROGRAM: &str = r##"
using Koke.Agent;
await using (var nameless = await KokeAgent.ConnectAsync(AgentEndpoint.Host(), name: "#"))
{
    if (nameless.Name is not null) return 2;
}
await using var agent = await KokeAgent.ConnectAsync(AgentEndpoint.Host(), name: "Test agent");
if (agent.Name is null) return 3;
if (!agent.Capabilities.IsSupersetOf(["agent_names", "seat_fallback", "end_reasons", "scroll_notches"])) return 4;
var input = await agent.RequestInputAsync(AgentTarget.Window(args[0]), SeatMode.Separate);
if (input is not { Seat: SeatMode.Existing, SeatFallback: true }) return 5;
if ((await agent.GetStatusAsync()).Grants is not [{ Seat: SeatMode.Existing, SeatFallback: true }]) return 6;
await input.ClickAsync(new LogicalPoint(5, 5));
AgentStatus status;
while ((status = await agent.GetStatusAsync()).Grants.Count > 0)
{
    await agent.WaitForGrantChangeAsync(status, TimeSpan.FromSeconds(10));
}
if (status.Ended is not [{ Reason: GrantEndReason.TakenBack } ended] || ended.Number != input.Number) return 7;
try
{
    await input.ClickAsync(new LogicalPoint(5, 5));
    return 8;
}
catch (AgentException e)
{
    return e is { Code: AgentErrorCode.InactiveGrant, EndReason: GrantEndReason.TakenBack } ? 0 : 9;
}
"##;
    let _alone = SDK.lock().unwrap_or_else(PoisonError::into_inner);
    falls_back_and_loses_its_grant(|dir, window| sdk_program(PROGRAM, dir, window));
}

#[test]
#[ignore = "runs kokectl, which another package builds"]
fn kokectl_uses_a_window_through_a_handle_once_allowed() {
    const SCRIPT: &str = r#"
set -eu
h=$("$1" agent open --window "$2" --screen --input)
"$1" agent wait "$h" --for active
trap '"$1" agent close "$h"' EXIT
"$1" agent status "$h" >status
test "$(grep -c 'active.*unused$' status)" = 2
"$1" agent observe "$h" --json -o window.png >seen
grep -q "\"bytes\":$(wc -c <window.png)[,}]" seen
head -c 4 window.png | grep -q PNG
"$1" agent click "$h" 5 5
"$1" agent scroll "$h" 6 6 0 2 --notches
"$1" agent close "$h"
trap - EXIT
! "$1" agent status "$h"
"#;
    let mut files = 0;
    clicks_and_scrolls_once(
        |_, window| kokectl_script(SCRIPT, window),
        |s| files = files.max(s.agent_observe.files_handed()),
    );
    assert_eq!(files, 1, "the image came as a file");
}

#[test]
#[ignore = "runs kokectl, which another package builds"]
fn kokectl_tells_its_name_its_seat_and_why_its_grant_ended() {
    const SCRIPT: &str = r##"
set -eux
nameless=$("$1" agent open --window "$2" --screen --name '#' 2>said)
grep 'number alone' said
"$1" agent close "$nameless"
h=$("$1" agent open --window "$2" --input --seat separate --name 'Test agent')
"$1" agent list >listed
grep 'Test agent' listed
"$1" agent wait "$h" --for active 2>said
grep existing said
"$1" agent status "$h" --json >status
grep '"seat":"existing"' status
grep '"seat_fallback":true' status
"$1" agent click "$h" 5 5
while "$1" agent status "$h" >status 2>said; do sleep 0.1; done
grep taken_back said
"##;
    falls_back_and_loses_its_grant(|_, window| kokectl_script(SCRIPT, window));
}
