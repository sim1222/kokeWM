// SPDX-License-Identifier: GPL-3.0-or-later

use std::ffi::OsString;
use std::io::{Read, Write};
use std::os::unix::net::UnixStream;
use std::process::{Command, Stdio};
use std::time::Duration;

use super::{forward_requests, mediate, sandbox};

#[test]
fn only_canonical_agent_operations_cross_the_relay() {
    for invalid in [
        r#"{"op":"offer","peer":1,"desktop":true}"#,
        r#"{"op":"list"}"#,
        r#"{"op":"allow"}"#,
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
fn sandbox_options_end_before_agent_arguments_and_only_runtime_paths_are_shared() {
    let argv: Vec<_> = ["sh", "-c", "true", "--share-net", "--bind", "/", "/"]
        .map(OsString::from)
        .into();
    let command = sandbox(&argv);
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
    let task = std::thread::spawn(move || mediate(child, socket));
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
    assert!(mediate(child, socket).is_err());
}
