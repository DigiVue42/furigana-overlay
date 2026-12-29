use std::io::{Read, Write};
use std::net::TcpStream;

use super::*;

#[test]
fn passkeys_are_four_clear_letters() {
    for _ in 0..200 {
        let key = passkey();
        assert_eq!(key.len(), 4);
        assert!(!key.contains(['0', 'O', '1', 'I']));
    }
    assert_ne!(secret(), secret());
}

#[test]
fn only_nearby_addresses_are_answered() {
    for (ip, near) in [
        ("192.168.1.20", true),
        ("10.0.0.3", true),
        ("172.20.1.1", true),
        ("100.101.2.3", true),
        ("127.0.0.1", true),
        ("8.8.8.8", false),
        ("172.32.0.1", false),
        ("2001:db8::1", false),
    ] {
        assert_eq!(is_near(ip.parse().unwrap()), near, "{ip}");
    }
}

#[test]
fn wrong_passkeys_lead_to_longer_and_longer_pauses() {
    let (mut guard, now) = (Guard::default(), Instant::now());
    for _ in 0..TRIES - 1 {
        guard.failed(now);
        assert_eq!(guard.wait(now), None);
    }
    guard.failed(now);
    assert_eq!(guard.wait(now), Some(PAUSE));
    let later = now + PAUSE;
    assert_eq!(guard.wait(later), None);
    guard.failed(later);
    assert_eq!(guard.wait(later), Some(PAUSE * 2));
    (0..20).for_each(|_| guard.failed(later));
    assert_eq!(guard.wait(later), Some(LONGEST_PAUSE));
}

/// Sends a request and returns the status and the body.
fn ask(port: u16, method: &str, path: &str, token: &str, body: &str) -> (u16, String) {
    let mut stream = TcpStream::connect(("127.0.0.1", port)).unwrap();
    write!(
        stream,
        "{method} {path} HTTP/1.1\r\nHost: x\r\nAuthorization: Bearer {token}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    )
    .unwrap();
    let mut answer = Vec::new();
    stream.read_to_end(&mut answer).unwrap();
    let answer = String::from_utf8_lossy(&answer).into_owned();
    let (head, body) = answer.split_once("\r\n\r\n").unwrap();
    (head[9..12].parse().unwrap(), body.to_string())
}

#[test]
fn a_phone_needs_the_link_and_the_passkey() {
    let folder = std::env::temp_dir().join(format!("furigana-phone-{}", std::process::id()));
    std::fs::create_dir_all(&folder).unwrap();
    store::use_data_dir(&folder);
    let engine = Engine::start(crate::engine::State::load(), || {});
    let mut phone = Phone::start(engine.clone());
    assert!(!phone.is_running());
    phone.switch(true);
    let port = phone.server.as_ref().unwrap().port;
    let link = format!("/{}/", lock(&phone.shared.config).link);
    let api = |call: &str| format!("{link}api/{call}");

    assert_eq!(ask(port, "GET", "/", "", "").0, 404);
    assert_eq!(ask(port, "GET", &format!("/{}/", secret()), "", "").0, 404);
    assert_eq!(ask(port, "GET", &link, "", "").0, 200);
    // Also as it is shown, without the slash, and with a capital letter.
    for typed in [link.trim_end_matches('/').to_string(), link.trim_end_matches('/').to_uppercase()] {
        let (status, _) = ask(port, "GET", &typed, "", "");
        assert_eq!(status, 302, "{typed}");
    }
    // A browser that tries https first is told at once that there is none.
    let (mut stream, started) = (TcpStream::connect(("127.0.0.1", port)).unwrap(), Instant::now());
    stream.write_all(&[0x16, 3, 1, 0, 5, 1, 0, 0, 1, 0]).unwrap();
    let mut alert = [0; 7];
    stream.read_exact(&mut alert).unwrap();
    assert_eq!(alert[0], 0x15);
    assert!(started.elapsed() < Duration::from_secs(1));
    for call in ["news", "words", "clear", "photo", "export"] {
        assert_eq!(ask(port, "POST", &api(call), "", "{}").0, 401, "{call}");
        assert_eq!(ask(port, "POST", &api(call), &secret(), "{}").0, 401, "{call}");
    }

    let key = phone.passkey();
    let unlock = |key: &str| ask(port, "POST", &api("unlock"), "", &format!(r#"{{"passkey":"{key}","device":"Test"}}"#));
    assert_eq!(unlock("0000").0, 403);
    let (status, body) = unlock(&key.to_lowercase());
    assert_eq!(status, 200);
    let token = serde_json::from_str::<serde_json::Value>(&body).unwrap()["token"].as_str().unwrap().to_string();

    // Known words outlast clearing the list, also from the phone.
    let word = |lemma: &str, reading: &str| crate::store::Entry { lemma: lemma.into(), reading: reading.into(), ..Default::default() };
    engine.log_words(vec![word("世界", "せかい"), word("勇者", "ゆうしゃ"), word("平和", "へいわ")]).unwrap();
    let call = |name: &str, body: &str| {
        let (status, body) = ask(port, "POST", &api(name), &token, body);
        assert_eq!(status, 200, "{body}");
        serde_json::from_str::<serde_json::Value>(&body).unwrap()
    };
    call("known", r#"{"lemma":"世界","reading":"せかい","known":true}"#);
    call("known", r#"{"kanji":"勇","known":true}"#);
    assert_eq!(call("words", r#"{"show":"learning"}"#)["total"], 2);
    call("clear", "{}");
    assert_eq!(call("words", r#"{"show":"learning"}"#)["total"], 0);
    assert_eq!(call("words", r#"{"show":"known"}"#)["rows"][0]["lemma"], "世界");
    assert_eq!(call("kanji", r#"{"show":"known"}"#)["rows"].as_array().unwrap().len(), 1);
    let saved: crate::store::Known = store::load("known.json");
    assert!(saved.words.contains("世界\tせかい") && saved.kanji.contains(&'勇'));

    // Neither the windows nor a way to choose one are offered.
    let news = call("news", "{}");
    assert!(news.get("windows").is_none());
    for name in ["watch", "windows"] {
        assert_eq!(ask(port, "POST", &api(name), &token, "{}").0, 400);
    }
    // The picture stays on the desktop unless it is shared there.
    assert_eq!(ask(port, "POST", &api("picture"), &token, "{}").0, 400);

    // Five mistakes close the door, even for the right passkey.
    (0..5).for_each(|_| assert_eq!(unlock("0000").0, 403));
    assert_eq!(unlock(&key).0, 429);
    phone.new_passkey();
    assert_ne!(phone.passkey(), key);
    assert_eq!(ask(port, "POST", &api("news"), &token, "{}").0, 401);
    assert_eq!(unlock(&phone.passkey()).0, 200);
    phone.switch(false);
    assert!(TcpStream::connect(("127.0.0.1", port)).is_err());
    drop(phone);
    std::fs::remove_dir_all(folder).unwrap();
}
