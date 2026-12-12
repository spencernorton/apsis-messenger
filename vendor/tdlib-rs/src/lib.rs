// Copyright 2020 - developers of the `grammers` project.
// Copyright 2021 - developers of the `tdlib-rs` project.
// Copyright 2024 - developers of the `tgt` and `tdlib-rs` projects.
//
// Licensed under the Apache License, Version 2.0 <LICENSE-APACHE or
// https://www.apache.org/licenses/LICENSE-2.0> or the MIT license
// <LICENSE-MIT or https://opensource.org/licenses/MIT>, at your
// option. This file may not be copied, modified, or distributed
// except according to those terms.
pub mod build;
mod generated;
mod observer;
mod tdjson;

pub use generated::{enums, functions, types};

use enums::Update;
use once_cell::sync::Lazy;
use serde_json::Value;
use std::sync::atomic::{AtomicU32, Ordering};

static EXTRA_COUNTER: AtomicU32 = AtomicU32::new(0);
static OBSERVER: Lazy<observer::Observer> = Lazy::new(observer::Observer::new);

/// Create a TdLib client returning its id. Note that to start receiving
/// updates for a client you need to send at least a request with it first.
pub fn create_client() -> i32 {
    tdjson::create_client()
}

/// One item of TdLib's output, in the order TdLib produced it.
pub enum Received {
    /// An update, with the id of the client it is for.
    Update(Update, i32),
    /// The answer to a request, not handed to the request yet: see [`Response::deliver`].
    Response(Response),
}

/// The answer to a request, held back so that it can be handed over in order.
///
/// TdLib describes objects in updates before an answer refers to them by id: it
/// sends `updateUser` for each contact before `getContacts` returns their ids. A
/// receiver that handles updates somewhere else (a main loop) should deliver an
/// answer only after it has handled every update received before it.
pub struct Response(Value);

impl Response {
    /// Completes the request this answers.
    pub fn deliver(self) {
        OBSERVER.notify(self.0);
    }
}

/// Receive a single update or answer from TdLib, without handing an answer to its
/// request: the caller does that with [`Response::deliver`], after the updates
/// received before it. Note that to start receiving updates for a client you need
/// to send at least a request with it first.
pub fn receive_in_order() -> Option<Received> {
    parse_received(&tdjson::receive(2.0)?)
}

/// Top-level fields that tell an answer from an update. Reading them skips the rest
/// without building a tree (`@extra`, on answers only, is a small number).
#[derive(serde::Deserialize)]
struct Head<'a> {
    #[serde(rename = "@extra")]
    extra: Option<Value>,
    #[serde(rename = "@client_id")]
    client_id: Option<i32>,
    #[serde(rename = "@type", borrow)]
    kind: Option<std::borrow::Cow<'a, str>>,
}

/// An answer stays JSON for its request; an update is parsed straight into its type,
/// without a `serde_json::Value` tree in between (most of what TDLib sends is updates).
fn parse_received(json: &str) -> Option<Received> {
    let head: Head = match serde_json::from_str(json) {
        Ok(head) => head,
        Err(e) => {
            log::warn!("Received malformed JSON from TDLib: {e}");
            return None;
        }
    };
    if head.extra.is_some() {
        let response: Value = serde_json::from_str(json).ok()?;
        return Some(Received::Response(Response(response)));
    }
    let Some(client_id) = head.client_id else {
        log::warn!("Received an update without a client id");
        return None;
    };
    // Never log the update itself: it can carry message text and other private data.
    match serde_json::from_str(json) {
        Ok(update) => Some(Received::Update(update, client_id)),
        Err(e) => {
            let kind = head.kind.as_deref().unwrap_or("?");
            log::warn!("Received an unknown update `{kind}`; reason: {e}");
            None
        }
    }
}

#[cfg(test)]
mod parse_tests {
    use super::*;

    #[test]
    fn answers_and_updates() {
        let answer = r#"{"@type":"ok","@extra":7,"@client_id":1}"#;
        assert!(matches!(parse_received(answer), Some(Received::Response(_))));
        let update = r#"{"@type":"updateOption","name":"version","value":{"@type":"optionValueString","value":"1.8.71"},"@client_id":3}"#;
        assert!(matches!(
            parse_received(update),
            Some(Received::Update(Update::Option(_), 3))
        ));
        assert!(parse_received(r#"{"@type":"updateOption","@client_id":3}"#).is_none());
        assert!(parse_received(r#"{"@type":"ok"}"#).is_none());
        assert!(parse_received("not json").is_none());
    }
}

/// Receive a single update or response from TdLib. If it's an update, it
/// returns a tuple with the `Update` and the associated `client_id`; an answer
/// is handed to its request at once (see [`receive_in_order`] to keep the order).
/// Note that to start receiving updates for a client you need to send
/// at least a request with it first.
pub fn receive() -> Option<(Update, i32)> {
    match receive_in_order()? {
        Received::Update(update, client_id) => Some((update, client_id)),
        Received::Response(response) => {
            response.deliver();
            None
        }
    }
}

pub(crate) async fn send_request(client_id: i32, mut request: Value) -> Value {
    let extra = EXTRA_COUNTER.fetch_add(1, Ordering::Relaxed);
    request["@extra"] = serde_json::to_value(extra).unwrap();

    let receiver = OBSERVER.subscribe(extra);
    tdjson::send(client_id, request.to_string());

    receiver.await.unwrap()
}
