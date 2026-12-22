//! Versioned JSON operation boundary over [`crate::messaging`] shared by the Python (PyO3),
//! Node (N-API), and browser (WASM) bindings.
//!
//! Private signing and decryption keys stay inside [`crate::keys::Keypair`] handles passed
//! directly from the host binding and never cross the JSON boundary.

use crate::keys::Keypair as WalletKeypair;
use crate::messaging::{
    crypto::{dm_topic, space_id, WalletKey},
    statement::{
        build_dm_message, build_public_message, build_public_mod_action, decode_and_verify,
        open_dm_message, open_public_message, open_public_mod_action, sign_statement,
    },
    AccountId, Channel, Error, ModAction, Scope, SpaceId, Statement,
};
use rand_core::OsRng;
use serde_json::{json, Map, Value};

fn err_str(kind: &'static str, msg: impl Into<String>) -> Value {
    json!({
        "version": 1,
        "error": { "kind": kind, "message": msg.into() }
    })
}

fn ok_val(value: Value) -> Value {
    json!({ "version": 1, "value": value })
}

fn hex_encode(bytes: &[u8]) -> String {
    format!("0x{}", hex::encode(bytes))
}

fn hex_decode(s: &str) -> Result<Vec<u8>, String> {
    let stripped = s.strip_prefix("0x").unwrap_or(s);
    hex::decode(stripped).map_err(|e| format!("invalid hex: {e}"))
}

fn req_str<'a>(obj: &'a Map<String, Value>, key: &str) -> Result<&'a str, String> {
    obj.get(key)
        .and_then(Value::as_str)
        .ok_or_else(|| format!("missing string field '{key}'"))
}

fn opt_str<'a>(obj: &'a Map<String, Value>, key: &str) -> Result<Option<&'a str>, String> {
    match obj.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(s)) => Ok(Some(s.as_str())),
        Some(_) => Err(format!("field '{key}' must be a string or null")),
    }
}

fn req_u64(obj: &Map<String, Value>, key: &str) -> Result<u64, String> {
    obj.get(key)
        .and_then(Value::as_u64)
        .ok_or_else(|| format!("missing u64 field '{key}'"))
}

fn opt_u64(obj: &Map<String, Value>, key: &str) -> Result<Option<u64>, String> {
    match obj.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(v) => v
            .as_u64()
            .map(Some)
            .ok_or_else(|| format!("field '{key}' must be a u64 or null")),
    }
}

fn req_u16(obj: &Map<String, Value>, key: &str) -> Result<u16, String> {
    let n = req_u64(obj, key)?;
    u16::try_from(n).map_err(|_| format!("field '{key}' out of u16 range"))
}

fn req_bool(obj: &Map<String, Value>, key: &str) -> Result<bool, String> {
    obj.get(key)
        .and_then(Value::as_bool)
        .ok_or_else(|| format!("missing bool field '{key}'"))
}

fn req_bytes(obj: &Map<String, Value>, key: &str) -> Result<Vec<u8>, String> {
    hex_decode(req_str(obj, key)?)
}

fn req_fixed<const N: usize>(obj: &Map<String, Value>, key: &str) -> Result<[u8; N], String> {
    let bytes = req_bytes(obj, key)?;
    bytes
        .try_into()
        .map_err(|_| format!("field '{key}' must be {N} bytes"))
}

fn opt_fixed<const N: usize>(
    obj: &Map<String, Value>,
    key: &str,
) -> Result<Option<[u8; N]>, String> {
    match opt_str(obj, key)? {
        None => Ok(None),
        Some(s) => {
            let bytes = hex_decode(s)?;
            bytes
                .try_into()
                .map(Some)
                .map_err(|_| format!("field '{key}' must be {N} bytes"))
        }
    }
}

fn wallet_from_signer(
    obj: &Map<String, Value>,
    signer: Option<&WalletKeypair>,
) -> Result<WalletKey, (&'static str, String)> {
    let genesis: [u8; 32] = req_fixed(obj, "genesis").map_err(|e| ("type", e))?;
    let kp = signer.ok_or(("invalid_key", "missing signer keypair".to_owned()))?;
    WalletKey::from_keypair(genesis, kp).map_err(map_proto_err)
}

fn author_or_signer(
    obj: &Map<String, Value>,
    wallet: &WalletKey,
    key: &str,
) -> Result<AccountId, (&'static str, String)> {
    Ok(opt_fixed(obj, key)
        .map_err(|e| ("type", e))?
        .unwrap_or_else(|| wallet.public()))
}

fn mod_action_from_json(v: &Value) -> Result<ModAction, String> {
    let obj = v.as_object().ok_or("action must be an object")?;
    match req_str(obj, "kind")? {
        "remove" => Ok(ModAction::Remove {
            target: req_fixed(obj, "target")?,
        }),
        "ban" => Ok(ModAction::Ban {
            account: req_fixed(obj, "account")?,
            active: req_bool(obj, "active")?,
        }),
        other => Err(format!(
            "unknown moderation action kind '{other}'; expected one of: remove, ban"
        )),
    }
}

fn mod_action_to_json(action: &ModAction) -> Value {
    match action {
        ModAction::Remove { target } => json!({ "kind": "remove", "target": hex_encode(target) }),
        ModAction::Ban { account, active } => {
            json!({ "kind": "ban", "account": hex_encode(account), "active": active })
        }
    }
}

fn map_proto_err(e: Error) -> (&'static str, String) {
    let kind = match e {
        Error::InvalidKey => "invalid_key",
        Error::InvalidSignature => "invalid_signature",
        Error::InvalidPayload(_) => "invalid_payload",
        Error::CryptoFailed => "crypto_failed",
        Error::Oversized { .. } => "oversized",
    };
    (kind, e.to_string())
}

fn dispatch(
    operation: &str,
    input: Value,
    signer: Option<&WalletKeypair>,
) -> Result<Value, (&'static str, String)> {
    let obj = input
        .as_object()
        .ok_or(("type", "input must be a JSON object".to_owned()))?;
    let arg_err = |e: String| ("type", e);

    match operation {
        "derive.space_id" => {
            let genesis: [u8; 32] = req_fixed(obj, "genesis").map_err(arg_err)?;
            let subnet = match opt_u64(obj, "netuid").map_err(arg_err)? {
                None => None,
                Some(n) => {
                    let netuid = u16::try_from(n)
                        .map_err(|_| ("type", "netuid out of u16 range".to_owned()))?;
                    let counter = req_u64(obj, "counter").map_err(arg_err)?;
                    Some((netuid, counter))
                }
            };
            Ok(json!({ "spaceId": hex_encode(&space_id(&genesis, subnet)) }))
        }
        "derive.dm_topic" => {
            let genesis: [u8; 32] = req_fixed(obj, "genesis").map_err(arg_err)?;
            let recipient: AccountId = req_fixed(obj, "recipient").map_err(arg_err)?;
            Ok(json!({ "topic": hex_encode(&dm_topic(&genesis, &recipient)) }))
        }
        "statement.hash" => {
            let raw = req_bytes(obj, "raw").map_err(arg_err)?;
            Ok(json!({ "hash": hex_encode(&Statement::hash_encoded(&raw)) }))
        }
        "statement.decode_header" => {
            let raw = req_bytes(obj, "raw").map_err(arg_err)?;
            let stmt =
                Statement::decode_canonical(&raw).map_err(|m| ("invalid_payload", m.to_owned()))?;
            let scope_json = serde_json::to_value(stmt.body.scope)
                .map_err(|e| ("invalid_payload", e.to_string()))?;
            Ok(json!({
                "hash": hex_encode(&Statement::hash_encoded(&raw)),
                "author": hex_encode(&stmt.body.author),
                "signer": hex_encode(&stmt.signer),
                "scope": scope_json,
                "channel": stmt.body.channel.as_ref().map(|c| hex_encode(c)),
                "time": stmt.body.time,
                "dataLen": stmt.body.data.len(),
            }))
        }
        "statement.sign_raw" => {
            let wallet = wallet_from_signer(obj, signer)?;
            let author = author_or_signer(obj, &wallet, "author")?;
            let scope: Scope = serde_json::from_value(
                obj.get("scope")
                    .cloned()
                    .ok_or(("type", "missing field 'scope'".to_owned()))?,
            )
            .map_err(|e| ("type", format!("invalid scope: {e}")))?;
            let channel: Option<Channel> = opt_fixed(obj, "channel").map_err(arg_err)?;
            let time_ms = req_u64(obj, "timeMs").map_err(arg_err)?;
            let data = req_bytes(obj, "data").map_err(arg_err)?;
            let verified = sign_statement(&wallet, author, scope, channel, time_ms, data)
                .map_err(map_proto_err)?;
            let raw = verified.encode();
            Ok(json!({
                "hash": hex_encode(&Statement::hash_encoded(&raw)),
                "raw": hex_encode(&raw),
            }))
        }
        "statement.verify" => {
            let genesis: [u8; 32] = req_fixed(obj, "genesis").map_err(arg_err)?;
            let raw = req_bytes(obj, "raw").map_err(arg_err)?;
            let verified = decode_and_verify(&genesis, &raw).map_err(map_proto_err)?;
            let scope_json = serde_json::to_value(verified.body.scope)
                .map_err(|e| ("invalid_payload", e.to_string()))?;
            Ok(json!({
                "hash": hex_encode(&Statement::hash_encoded(&raw)),
                "author": hex_encode(&verified.body.author),
                "signer": hex_encode(&verified.signer),
                "scope": scope_json,
                "channel": verified.body.channel.as_ref().map(|c| hex_encode(c)),
                "time": verified.body.time,
                "data": hex_encode(&verified.body.data),
            }))
        }
        "public.build_message" => {
            let wallet = wallet_from_signer(obj, signer)?;
            let author = author_or_signer(obj, &wallet, "author")?;
            let space: SpaceId = req_fixed(obj, "space").map_err(arg_err)?;
            let channel_id = req_u16(obj, "channelId").map_err(arg_err)?;
            let time_ms = req_u64(obj, "timeMs").map_err(arg_err)?;
            let data = req_bytes(obj, "data").map_err(arg_err)?;
            let verified = build_public_message(&wallet, author, space, channel_id, time_ms, data)
                .map_err(map_proto_err)?;
            let raw = verified.encode();
            Ok(json!({
                "hash": hex_encode(&Statement::hash_encoded(&raw)),
                "raw": hex_encode(&raw),
            }))
        }
        "public.open_message" => {
            let genesis: [u8; 32] = req_fixed(obj, "genesis").map_err(arg_err)?;
            let raw = req_bytes(obj, "raw").map_err(arg_err)?;
            let space: SpaceId = req_fixed(obj, "space").map_err(arg_err)?;
            let channel_id = req_u16(obj, "channelId").map_err(arg_err)?;
            let verified = decode_and_verify(&genesis, &raw).map_err(map_proto_err)?;
            let data = open_public_message(&space, channel_id, &verified).map_err(map_proto_err)?;
            Ok(json!({
                "hash": hex_encode(&Statement::hash_encoded(&raw)),
                "author": hex_encode(&verified.body.author),
                "signer": hex_encode(&verified.signer),
                "time": verified.body.time,
                "data": hex_encode(&data),
            }))
        }
        "public.build_mod_action" => {
            let wallet = wallet_from_signer(obj, signer)?;
            let moderator = author_or_signer(obj, &wallet, "moderator")?;
            let space: SpaceId = req_fixed(obj, "space").map_err(arg_err)?;
            let time_ms = req_u64(obj, "timeMs").map_err(arg_err)?;
            let action = mod_action_from_json(
                obj.get("action")
                    .ok_or(("type", "missing field 'action'".to_owned()))?,
            )
            .map_err(arg_err)?;
            let verified = build_public_mod_action(&wallet, moderator, space, time_ms, &action)
                .map_err(map_proto_err)?;
            let raw = verified.encode();
            Ok(json!({
                "hash": hex_encode(&Statement::hash_encoded(&raw)),
                "raw": hex_encode(&raw),
            }))
        }
        "public.open_mod_action" => {
            let genesis: [u8; 32] = req_fixed(obj, "genesis").map_err(arg_err)?;
            let raw = req_bytes(obj, "raw").map_err(arg_err)?;
            let space: SpaceId = req_fixed(obj, "space").map_err(arg_err)?;
            let verified = decode_and_verify(&genesis, &raw).map_err(map_proto_err)?;
            let action = open_public_mod_action(&space, &verified).map_err(map_proto_err)?;
            Ok(json!({
                "hash": hex_encode(&Statement::hash_encoded(&raw)),
                "author": hex_encode(&verified.body.author),
                "signer": hex_encode(&verified.signer),
                "time": verified.body.time,
                "action": mod_action_to_json(&action),
            }))
        }
        "dm.build_message" => {
            let wallet = wallet_from_signer(obj, signer)?;
            let author = author_or_signer(obj, &wallet, "author")?;
            let recipient: AccountId = req_fixed(obj, "recipient").map_err(arg_err)?;
            let time_ms = req_u64(obj, "timeMs").map_err(arg_err)?;
            let data = req_bytes(obj, "data").map_err(arg_err)?;
            let verified = build_dm_message(&wallet, author, recipient, time_ms, &data, &mut OsRng)
                .map_err(map_proto_err)?;
            let raw = verified.encode();
            let topic = match verified.body.scope {
                Scope::Private { topic } => topic,
                _ => [0u8; 32],
            };
            Ok(json!({
                "hash": hex_encode(&Statement::hash_encoded(&raw)),
                "raw": hex_encode(&raw),
                "topic": hex_encode(&topic),
            }))
        }
        "dm.open_message" => {
            let wallet = wallet_from_signer(obj, signer)?;
            let raw = req_bytes(obj, "raw").map_err(arg_err)?;
            let recipient: Option<AccountId> = opt_fixed(obj, "recipient").map_err(arg_err)?;
            let verified = decode_and_verify(&wallet.genesis(), &raw).map_err(map_proto_err)?;
            let data =
                open_dm_message(&wallet, recipient.as_ref(), &verified).map_err(map_proto_err)?;
            Ok(json!({
                "hash": hex_encode(&Statement::hash_encoded(&raw)),
                "author": hex_encode(&verified.body.author),
                "signer": hex_encode(&verified.signer),
                "time": verified.body.time,
                "data": hex_encode(&data),
            }))
        }
        other => Err((
            "unknown_operation",
            format!("unknown messaging operation '{other}'"),
        )),
    }
}

/// Versioned JSON bridge entry point exposed by PyO3, N-API, and WASM bindings.
pub fn dispatch_json(operation: &str, input: &str, signer: Option<&WalletKeypair>) -> String {
    let parsed: Result<Value, (&'static str, String)> = serde_json::from_str(input)
        .map_err(|e| ("type", format!("invalid messaging input JSON: {e}")));
    match parsed.and_then(|v| dispatch(operation, v, signer)) {
        Ok(value) => ok_val(value).to_string(),
        Err((kind, msg)) => err_str(kind, msg).to_string(),
    }
}
