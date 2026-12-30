// SPDX-License-Identifier: GPL-3.0-or-later

use std::ffi::OsString;
use std::io::{BufRead, BufReader, Read, Write};
use std::os::unix::net::UnixStream;
use std::process::{Command, Stdio};
use std::time::Duration;

use super::{forward_requests, mediate, sandbox};

#[test]
fn only_canonical_agent_operations_cross_the_relay() {
    for invalid in [
        r#"{"op":"offer","peer":1,"desktop":true}"#,
        r#"{"op":"offer","peer":1,"desktop":true,"access":"both"}"#,
        r#"{"op":"list"}"#,
        r#"{"op":"allow"}"#,
        r#"{"op":"launch","argv":["sh"]}"#,
        r#"{"op":"create"}"#,
        r#"{"op":"attach"}"#,
        r#"{"op":"close"}"#,
        r#"{"op":"image_fd","epoch":1,"observation":"o-1"}"#,
        r#"{"op":"status","o\u0070":"offer"}"#,
        r#"{"op":"status"} {"op":"list"}"#,
        r#"{"op":"Status"}"#,
        "garbage",
        "",
    ] {
        let mut sent = Vec::new();
        assert!(forward_requests(format!("{invalid}\n").as_bytes(), &mut sent).is_err());
        assert!(sent.is_empty(), "{invalid}");
    }
    let mut sent = Vec::new();
    assert!(forward_requests(&b"{\"op\":\"status\"}"[..], &mut sent).is_err());
    let too_long = format!("{}{{\"op\":\"status\"}}\n", " ".repeat(16384));
    assert!(forward_requests(too_long.as_bytes(), &mut sent).is_err());
    assert!(sent.is_empty());
    forward_requests(
        &b" { \"op\" : \"status\" } \n{\"op\":\"release\",\"epoch\":3}\n"[..],
        &mut sent,
    )
    .unwrap();
    assert_eq!(
        sent,
        b"{\"op\":\"status\"}\n{\"epoch\":3,\"op\":\"release\"}\n"
    );
}

#[test]
fn requests_preserve_the_seat_choice_or_its_absence() {
    for request in [
        r#"{"access":"both","desktop":true,"op":"request","seat":"existing"}"#,
        r#"{"desktop":true,"op":"request"}"#,
        r#"{"op":"request","window":"00000001.1"}"#,
        r#"{"desktop":true,"op":"request","seat":"separate"}"#,
        r#"{"op":"request","seat":"existing","window":"00000001.1"}"#,
    ] {
        let line = format!("{request}\n");
        let mut sent = Vec::new();
        forward_requests(line.as_bytes(), &mut sent).unwrap();
        assert_eq!(sent, line.as_bytes());
    }
}

#[test]
fn version_2_requests_cross_the_relay() {
    for op in [
        "hello",
        "observe",
        "image_read",
        "click",
        "scroll_at",
        "chord",
        "wait",
    ] {
        let line = format!("{{\"id\":7,\"op\":\"{op}\"}}\n");
        let mut sent = Vec::new();
        forward_requests(line.as_bytes(), &mut sent).unwrap();
        assert_eq!(sent, line.as_bytes());
    }
}

#[test]
fn only_dotnet_adds_its_runtime_and_the_sandboxes_own_proc() {
    let argv = [OsString::from("dotnet"), OsString::from("--info")];
    let args = |dotnet| -> Vec<OsString> {
        let command = sandbox(&argv, dotnet);
        command.get_args().map(Into::into).collect()
    };
    let (plain, dotnet) = (args(false), args(true));
    let shared = plain.len() - argv.len() - 1;
    assert_eq!(dotnet[..shared], plain[..shared]);
    assert_eq!(dotnet[dotnet.len() - 3..], plain[shared..]);
    let added: Vec<_> = dotnet[shared..dotnet.len() - 3]
        .iter()
        .map(|a| a.to_str().unwrap())
        .collect();
    assert_eq!(
        added
            .iter()
            .filter(|a| a.starts_with("--"))
            .collect::<Vec<_>>(),
        [
            &"--proc",
            &"--ro-bind",
            &"--setenv",
            &"--setenv",
            &"--setenv"
        ]
    );
    assert_eq!(
        added[2..5],
        ["--ro-bind", "/usr/share/dotnet", "/usr/share/dotnet"]
    );
}

/// A piece of an observation is longer than any request may be; a reply past 64 KiB ends the
/// agent.
#[test]
fn replies_have_a_larger_limit_than_requests() {
    for (length, passes) in [(60_000, true), (70_000, false)] {
        let (socket, server) = UnixStream::pair().unwrap();
        let child = Command::new("/bin/sh")
            .args(["-c", "read -r reply && test ${#reply} -gt 60000"])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        let writing = std::thread::spawn(move || {
            let _ = writeln!(&server, r#"{{"data":"{}"}}"#, "A".repeat(length));
            let _ = (&server).read(&mut [0]);
        });
        assert_eq!(mediate(child, socket, None).is_ok(), passes, "{length}");
        writing.join().unwrap();
    }
}

#[test]
fn sandbox_options_end_before_agent_arguments_and_only_runtime_paths_are_shared() {
    let argv: Vec<_> = ["sh", "-c", "true", "--share-net", "--bind", "/", "/"]
        .map(OsString::from)
        .into();
    let command = sandbox(&argv, false);
    assert_eq!(command.get_program(), "/usr/bin/bwrap");
    let args: Vec<_> = command.get_args().map(|a| a.to_str().unwrap()).collect();
    let (options, child) = args.split_at(args.iter().position(|&s| s == "--").unwrap());
    assert_eq!(&child[1..], argv.as_slice());
    for required in [
        "--unshare-net",
        "--unshare-user",
        "--disable-userns",
        "--unshare-ipc",
        "--unshare-pid",
        "--die-with-parent",
        "--new-session",
        "--clearenv",
    ] {
        assert!(options.contains(&required), "{required}");
    }
    for forbidden in [
        "--share-net",
        "--bind",
        "--proc",
        "--dev",
        "/home",
        "/run",
        "/etc",
    ] {
        assert!(!options.contains(&forbidden), "{forbidden}");
    }
    for mount in options.windows(3).filter(|m| m[0].starts_with("--ro-bind")) {
        assert!(matches!(mount[1], "/usr/bin" | "/usr/lib" | "/usr/lib64"));
        assert_eq!(mount[1], mount[2]);
    }
}

#[test]
fn stdio_exchanges_lines_both_ways_and_closes_the_socket_on_exit() {
    let (socket, mut server) = UnixStream::pair().unwrap();
    server
        .set_read_timeout(Some(Duration::from_secs(2)))
        .unwrap();
    let child = Command::new("/bin/sh")
        .args([
            "-c",
            r#"echo '{"op":"status"}'; read -r reply && test "$reply" = '{"ok":true,"seat":"existing"}'"#,
        ])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let task = std::thread::spawn(move || mediate(child, socket, None));
    let mut bytes = [0; 16];
    server.read_exact(&mut bytes).unwrap();
    assert_eq!(&bytes, b"{\"op\":\"status\"}\n");
    server
        .write_all(b"{\"ok\":true,\"seat\":\"existing\"}\n")
        .unwrap();
    assert_eq!(server.read(&mut bytes).unwrap(), 0);
    task.join().unwrap().unwrap();
}

#[test]
fn a_lost_server_ends_a_waiting_agent() {
    let (socket, server) = UnixStream::pair().unwrap();
    let child = Command::new("/bin/sh")
        .args(["-c", "read -r reply"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    drop(server);
    assert!(mediate(child, socket, None).is_err());
}

/// The isolated agent has pipes, which carry no file descriptors.
#[test]
fn no_reply_tells_an_isolated_agent_that_files_are_handed_over() {
    let told = r#"{"capabilities":["observe","joint_request","image_fd","wait"],"environment":"dedicated","id":1,"ok":true}"#;
    let passed = r#"{"capabilities":["observe","joint_request","wait"],"environment":"dedicated","id":1,"ok":true}"#;
    let script = format!(
        r#"
echo '{{"id":1,"op":"hello","version":2}}'
read -r first && test "$first" = '{passed}' || exit 1
echo '{{"id":2,"op":"status"}}'
read -r later && test "$later" = '{passed}'"#
    );
    for environment in [None, Some("dedicated")] {
        let (socket, server) = UnixStream::pair().unwrap();
        server
            .set_read_timeout(Some(Duration::from_secs(5)))
            .unwrap();
        let child = Command::new("/bin/sh")
            .args(["-c", &script])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        let task = std::thread::spawn(move || mediate(child, socket, environment));
        let mut server = BufReader::new(server);
        for _ in 0..2 {
            let mut line = String::new();
            assert!(server.read_line(&mut line).unwrap() > 0, "{environment:?}");
            writeln!(server.get_mut(), "{told}").unwrap();
        }
        task.join().unwrap().unwrap();
    }
}

/// `agent run --session` checks the connection the agent uses, not another one before it.
#[test]
fn a_dedicated_session_is_checked_on_the_agents_own_connection() {
    let script = r#"
echo '{"id":1,"op":"hello","version":2}'
echo '{"id":2,"op":"status"}'
read -r hello && read -r status"#;
    let start = |script: &str| {
        Command::new("/bin/sh")
            .args(["-c", script])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap()
    };
    for (environment, passes) in [("dedicated", true), ("host", false)] {
        let (socket, server) = UnixStream::pair().unwrap();
        server
            .set_read_timeout(Some(Duration::from_secs(5)))
            .unwrap();
        let child = start(script);
        let task = std::thread::spawn(move || mediate(child, socket, Some("dedicated")));
        let mut server = BufReader::new(server);
        let mut line = String::new();
        server.read_line(&mut line).unwrap();
        assert_eq!(line, "{\"id\":1,\"op\":\"hello\",\"version\":2}\n");
        let hello = format!("{{\"environment\":\"{environment}\",\"id\":1,\"ok\":true}}\n");
        server.get_mut().write_all(hello.as_bytes()).unwrap();
        line.clear();
        let more = server.read_line(&mut line).unwrap();
        assert_eq!(more > 0, passes, "{environment}: {line}");
        if passes {
            let _ = server.get_mut().write_all(b"{\"id\":2,\"ok\":true}\n");
        }
        assert_eq!(task.join().unwrap().is_ok(), passes, "{environment}");
    }

    let (socket, mut server) = UnixStream::pair().unwrap();
    let child = start("echo '{\"op\":\"status\"}'; read -r reply");
    assert!(mediate(child, socket, Some("dedicated")).is_err());
    assert_eq!(server.read(&mut [0]).unwrap(), 0, "nothing without hello");
}

/// An older kokeWM refuses a hello with a field it does not know, and the agent says it again.
#[test]
fn an_agent_may_greet_again_after_a_refusal_but_do_nothing_else() {
    let start = |then: &str| {
        let script = format!(
            r#"
echo '{{"id":1,"name":"a","op":"hello","version":2}}'
read -r refused
case "$refused" in *invalid_request*) ;; *) exit 1;; esac
echo '{{"id":2,"op":"{then}","version":2}}'
read -r reply"#
        );
        Command::new("/bin/sh")
            .args(["-c", &script])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap()
    };
    for (then, passes) in [("hello", true), ("status", false)] {
        let (socket, server) = UnixStream::pair().unwrap();
        server
            .set_read_timeout(Some(Duration::from_secs(5)))
            .unwrap();
        let child = start(then);
        let task = std::thread::spawn(move || mediate(child, socket, Some("dedicated")));
        let mut server = BufReader::new(server);
        let mut line = String::new();
        server.read_line(&mut line).unwrap();
        let refusal = b"{\"code\":\"invalid_request\",\"id\":1,\"ok\":false}\n";
        server.get_mut().write_all(refusal).unwrap();
        line.clear();
        let more = server.read_line(&mut line).unwrap();
        assert_eq!(more > 0, passes, "{line}");
        if passes {
            assert_eq!(line, "{\"id\":2,\"op\":\"hello\",\"version\":2}\n");
            let hello = b"{\"environment\":\"dedicated\",\"id\":2,\"ok\":true}\n";
            server.get_mut().write_all(hello).unwrap();
        }
        assert_eq!(task.join().unwrap().is_ok(), passes, "{then}");
    }
}
