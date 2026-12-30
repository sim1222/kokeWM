// SPDX-License-Identifier: GPL-3.0-or-later

use std::fs::File;
use std::io::BufRead as _;
use std::os::fd::AsFd as _;
use std::thread::JoinHandle;

use rustix::fs::SealFlags;
use rustix::process::Uid;
use serde_json::json;

use super::*;
use crate::agent::connection::tests::send_with;
use crate::agent::sealed::tests::file;

#[test]
fn only_the_brokers_own_user_is_admitted() {
    let user = Uid::from_raw(1000);
    assert!(admits(user, user));
    assert!(!admits(Uid::ROOT, user));
    assert!(!admits(Uid::from_raw(1001), user));
}

const PICTURE: &[u8] = b"\x89PNG\r\n\x1a\nthe fake's observation, in several pieces";
const PIECE: usize = 16;

fn seals() -> SealFlags {
    SealFlags::SHRINK | SealFlags::GROW | SealFlags::WRITE | SealFlags::SEAL
}

/// The reply that hands over `file`, which has the bytes of [`PICTURE`].
fn handed(file: File) -> (Value, Option<File>) {
    let reply = json!({"ok":true,"bytes":PICTURE.len(),"fd":true});
    (reply, Some(file))
}

fn refusal(code: &str) -> (Value, Option<File>) {
    (json!({"ok":false,"code":code,"error":code}), None)
}

/// The picture a broker gets from a kokeWM of these `capabilities` that answers `image_fd`
/// with `told`, and the operations it asked for after `hello`.
fn picture(
    capabilities: Value,
    told: impl FnOnce() -> (Value, Option<File>) + Send + 'static,
) -> (Result<Vec<u8>, CallError>, Vec<String>) {
    let (stream, server) = UnixStream::pair().unwrap();
    let kokewm: JoinHandle<Vec<String>> = thread::spawn(move || {
        let (mut told, mut ops) = (Some(told), Vec::new());
        for line in BufReader::new(&server).lines() {
            let request: Value = serde_json::from_str(&line.unwrap()).unwrap();
            let op = request["op"].as_str().unwrap().to_owned();
            let (mut reply, file) = match op.as_str() {
                "hello" => {
                    let hello = json!({"ok":true,"version":2,"environment":"host",
                        "capabilities":capabilities});
                    (hello, None)
                }
                "image_fd" => {
                    assert_eq!(request["epoch"], 7);
                    assert_eq!(request["observation"], "o-1");
                    told.take().unwrap()()
                }
                "image_read" => {
                    let from = request["offset"].as_u64().unwrap() as usize;
                    let piece = &PICTURE[from..(from + PIECE).min(PICTURE.len())];
                    let data = BASE64_STANDARD.encode(piece);
                    (json!({"ok":true,"data":data}), None)
                }
                "status" => {
                    let ended = json!([{"grant":3,"reason":"taken_back"}]);
                    (json!({"ok":true,"grants":[],"ended":ended}), None)
                }
                other => panic!("{other}"),
            };
            if op != "hello" {
                ops.push(op);
            }
            reply["id"] = request["id"].clone();
            let line = format!("{reply}\n");
            match file {
                Some(file) => send_with(&server, line.as_bytes(), &[file.as_fd()]),
                None => (&server).write_all(line.as_bytes()).unwrap(),
            }
        }
        ops
    });
    let connection = Connection::open(stream, "host", None).unwrap();
    let mut grants = Grants::new(connection, Vec::new());
    grants.asked.push(Asked {
        access: "screen",
        grant: 3,
    });
    let seen = json!({"observation":"o-1","image":{"format":"png","bytes":PICTURE.len()}});
    let picture = grants.picture(&7.into(), &seen);
    drop(grants);
    (picture, kokewm.join().unwrap())
}

fn with_files() -> Value {
    json!(["observe", "image_fd"])
}

/// The operations of a picture read piece by piece, after those of `first`.
fn then_pieces(first: &[&str]) -> Vec<String> {
    let pieces = std::iter::repeat_n(&"image_read", PICTURE.len().div_ceil(PIECE));
    first.iter().chain(pieces).map(|op| (*op).into()).collect()
}

#[test]
fn a_picture_is_taken_from_the_file_kokewm_hands_over() {
    let (picture, ops) = picture(with_files(), || handed(file(PICTURE, seals())));
    assert_eq!(picture.unwrap(), PICTURE);
    assert_eq!(ops, ["image_fd"]);
}

#[test]
fn a_kokewm_that_hands_over_no_files_is_not_asked_for_one() {
    let (picture, ops) = picture(json!(["observe"]), || unreachable!());
    assert_eq!(picture.unwrap(), PICTURE);
    assert_eq!(ops, then_pieces(&[]));
}

#[test]
fn a_refused_file_is_read_in_pieces_instead() {
    for code in ["limit", "unsupported", "invalid_command"] {
        let (picture, ops) = picture(with_files(), move || refusal(code));
        assert_eq!(picture.unwrap(), PICTURE, "{code}");
        assert_eq!(ops, then_pieces(&["image_fd"]), "{code}");
    }
}

#[test]
fn a_file_that_is_not_as_told_is_not_used() {
    type Told = fn() -> (Value, Option<File>);
    let wrong: [(&str, Told); 6] = [
        ("unsealed", || handed(file(PICTURE, SealFlags::empty()))),
        ("not sealed for good", || {
            handed(file(PICTURE, seals() - SealFlags::SEAL))
        }),
        ("short", || handed(file(&PICTURE[1..], seals()))),
        ("no memory file", || {
            handed(File::open("/dev/zero").unwrap())
        }),
        ("told of another size", || {
            let (mut reply, file) = handed(file(PICTURE, seals()));
            reply["bytes"] = (PICTURE.len() - 1).into();
            (reply, file)
        }),
        ("lost on the way", || {
            (handed(file(PICTURE, seals())).0, None)
        }),
    ];
    for (what, told) in wrong {
        let (picture, ops) = picture(with_files(), told);
        assert_eq!(picture.unwrap(), PICTURE, "{what}");
        assert_eq!(ops, then_pieces(&["image_fd"]), "{what}");
    }
}

#[test]
fn a_file_refused_for_want_of_a_grant_or_an_image_is_an_error() {
    for code in ["access_not_granted", "locked", "stale_observation", "busy"] {
        let (picture, ops) = picture(with_files(), move || refusal(code));
        let told = picture.unwrap_err();
        assert!(matches!(told, CallError::Refused { code: told, .. } if told == code));
        assert_eq!(ops, ["image_fd"], "{code}");
    }
    let (picture, ops) = picture(with_files(), || refusal("inactive_grant"));
    let CallError::Refused { code, message } = picture.unwrap_err() else {
        panic!("a refusal");
    };
    assert_eq!(code, "inactive_grant");
    assert!(message.contains("the screen grant ended"), "{message}");
    assert_eq!(ops, ["image_fd", "status"]);
}
