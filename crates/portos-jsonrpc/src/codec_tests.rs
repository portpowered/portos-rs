use super::*;
use crate::Codex;
use serde_json::json;

#[test]
fn exact_byte_limit_and_fragmented_utf8_decode() -> Result<(), Error> {
    let frame = br#"{"method":"future/notification","params":{"value":7}}"#;
    let mut decoder = Decoder::<Codex>::new(frame.len())?;
    for byte in frame {
        assert!(decoder.push(*byte)?.is_none());
    }
    let Some(Message::Notification { method, params, .. }) = decoder.push(b'\n')? else {
        return Err(Error::Malformed);
    };
    assert_eq!(method, "future/notification");
    assert_eq!(params, json!({"value": 7}));
    let value = json!({"method": "synthetic", "params": "é"});
    let encoded = encode(&value, 1024)?;
    for byte in &encoded[..encoded.len() - 1] {
        assert!(decoder.push(*byte)?.is_none());
    }
    let Some(Message::Notification { params, .. }) = decoder.push(b'\n')? else {
        return Err(Error::Malformed);
    };
    assert_eq!(params, json!("é"));
    Ok(())
}

#[test]
fn oversize_and_invalid_lines_close_decoder_without_payload_diagnostics() -> Result<(), Error> {
    let mut decoder = Decoder::<Codex>::new(2)?;
    decoder.push(b'{')?;
    decoder.push(b'}')?;
    assert!(matches!(decoder.push(b' '), Err(Error::LineTooLong)));
    assert!(matches!(decoder.push(b'\n'), Err(Error::Disconnected)));
    let mut decoder = Decoder::<Codex>::new(64)?;
    for byte in b"synthetic-private-content" {
        decoder.push(*byte)?;
    }
    let error = decoder.push(b'\n').err().ok_or(Error::Malformed)?;
    assert_eq!(error.to_string(), "JSON-RPC: Malformed");
    assert!(matches!(decoder.push(b'\n'), Err(Error::Disconnected)));
    Ok(())
}

#[test]
fn partial_eof_is_terminal_and_newlines_are_not_optional() -> Result<(), Error> {
    let mut decoder = Decoder::<Codex>::new(64)?;
    for byte in b"{\"id\":1,\"result\":null}" {
        assert!(decoder.push(*byte)?.is_none());
    }
    assert_eq!(decoder.eof(), Error::Disconnected);
    assert!(matches!(decoder.push(b'\n'), Err(Error::Disconnected)));
    Ok(())
}

#[test]
fn encoder_counts_escaped_bytes_and_excludes_only_lf() -> Result<(), Error> {
    let value = json!({"result": "\n\"é"});
    let expected = serde_json::to_vec(&value).map_err(|_| Error::Malformed)?;
    let encoded = encode(&value, expected.len())?;
    assert_eq!(&encoded[..expected.len()], expected);
    assert_eq!(encoded.last(), Some(&b'\n'));
    assert_eq!(encode(&value, expected.len() - 1), Err(Error::LineTooLong));
    assert_eq!(encode(&value, 0), Err(Error::InvalidLimits));
    assert!(matches!(Decoder::<Codex>::new(0), Err(Error::InvalidLimits)));
    Ok(())
}

#[test]
fn ambiguous_and_wrongly_typed_envelopes_are_rejected() {
    for frame in [
        "[]",
        "{}",
        r#"{"method":7}"#,
        r#"{"method":"a","result":3}"#,
        r#"{"id":null,"result":3}"#,
        r#"{"id":1.5,"result":3}"#,
        r#"{"id":1,"result":3,"error":{"code":1,"message":"x"}}"#,
        r#"{"id":1,"error":{"code":"x","message":"x"}}"#,
        r#"{"id":1,"error":{"code":3}}"#,
        r#"{"jsonrpc":"2.0","id":1,"result":3}"#,
    ] {
        assert!(
            matches!(decode::<Codex>(frame.as_bytes()), Err(Error::Malformed)),
            "{frame}"
        );
    }
}

struct InvalidValue;
impl Serialize for InvalidValue {
    fn serialize<S: serde::Serializer>(&self, _: S) -> Result<S::Ok, S::Error> {
        Err(serde::ser::Error::custom("synthetic-private-content"))
    }
}

#[test]
fn serialization_failure_exposes_no_partial_frame_or_custom_error_text() {
    assert_eq!(encode(&InvalidValue, 128), Err(Error::Malformed));
}

#[test]
fn strict_json_rpc_requires_the_version_member_and_codex_refuses_it() {
    use crate::JsonRpc2;
    for frame in [
        r#"{"jsonrpc":"2.0","id":1,"result":3}"#,
        r#"{"jsonrpc":"2.0","method":"note"}"#,
        r#"{"jsonrpc":"2.0","id":"a","error":{"code":-32603,"message":"workspace routing discovery failed"}}"#,
    ] {
        assert!(decode::<JsonRpc2>(frame.as_bytes()).is_ok(), "{frame}");
        assert!(
            matches!(decode::<Codex>(frame.as_bytes()), Err(Error::Malformed)),
            "{frame}"
        );
    }
    for frame in [
        r#"{"id":1,"result":3}"#,
        r#"{"jsonrpc":"1.0","id":1,"result":3}"#,
        r#"{"jsonrpc":2,"id":1,"result":3}"#,
    ] {
        assert!(
            matches!(decode::<JsonRpc2>(frame.as_bytes()), Err(Error::Malformed)),
            "{frame}"
        );
    }
    // Transient classes belong to a dialect: strict JSON-RPC has none.
    let failure = br#"{"jsonrpc":"2.0","id":1,"error":{"code":-32603,"message":"workspace routing discovery failed"}}"#;
    assert!(matches!(
        decode::<JsonRpc2>(failure),
        Ok(Message::Failure { retryable: false, .. })
    ));
}
