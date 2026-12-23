//! Versioned JSON operation boundary over [`crate::messaging`] shared by PyO3, N-API, and WASM.

use crate::keys::Keypair as WalletKeypair;
use crate::messaging::{
    crypto::{dm_topic, group_topic, WalletKey},
    statement::{
        build_dm_message, build_group_message, build_public_message, build_public_mod_action,
        build_self_record, decode_and_verify, open_dm_message, open_group_message,
        open_public_mod_action, open_self_record, profile_topic, self_record_topic, sign_statement,
        slot_id, space_meta_topic, VerifiedStatement,
    },
    AccountId, Channel, Error, ModAction, Scope, SpaceId, Statement,
};
use codec::Encode;
use rand_core::{OsRng, RngCore};
use serde::Deserialize;
use serde_json::{json, Value};
use subtensor_statement::HexBytes32;

type BridgeErr = (&'static str, String);

fn hex_encode(bytes: &[u8]) -> String {
    format!("0x{}", hex::encode(bytes))
}

fn hex_decode(s: &str) -> Result<Vec<u8>, BridgeErr> {
    hex::decode(s.strip_prefix("0x").unwrap_or(s))
        .map_err(|e| ("type", format!("invalid hex: {e}")))
}

fn parse<T: for<'de> Deserialize<'de>>(input: &str) -> Result<T, BridgeErr> {
    serde_json::from_str(input).map_err(|e| ("type", format!("invalid input: {e}")))
}

fn map_err(e: Error) -> BridgeErr {
    let kind = match e {
        Error::InvalidKey => "invalid_key",
        Error::InvalidSignature => "invalid_signature",
        Error::InvalidPayload(_) => "invalid_payload",
        Error::CryptoFailed => "crypto_failed",
        Error::Oversized { .. } => "oversized",
    };
    (kind, e.to_string())
}

fn wallet_key(genesis: HexBytes32, signer: Option<&WalletKeypair>) -> Result<WalletKey, BridgeErr> {
    let kp = signer.ok_or(("invalid_key", "missing signer keypair".to_owned()))?;
    WalletKey::from_keypair(genesis.0, kp).map_err(map_err)
}

fn built_json(stmt: &VerifiedStatement, topic: Option<[u8; 32]>) -> Value {
    let raw = stmt.encode();
    let hash = hex_encode(&Statement::hash_encoded(&raw));
    match topic {
        Some(t) => json!({ "hash": hash, "raw": hex_encode(&raw), "topic": hex_encode(&t) }),
        None => json!({ "hash": hash, "raw": hex_encode(&raw) }),
    }
}

fn opened_json(raw: &[u8], stmt: &VerifiedStatement, data: &[u8]) -> Value {
    json!({
        "hash": hex_encode(&Statement::hash_encoded(raw)),
        "author": hex_encode(&stmt.body.author),
        "signer": hex_encode(&stmt.signer),
        "time": stmt.body.time,
        "data": hex_encode(data),
    })
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct DmTopicIn {
    genesis: HexBytes32,
    recipient: HexBytes32,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct GenesisIn {
    genesis: HexBytes32,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct GroupTopicIn {
    genesis: HexBytes32,
    group_key: HexBytes32,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct VerifyIn {
    genesis: HexBytes32,
    raw: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct SignRawIn {
    genesis: HexBytes32,
    author: Option<HexBytes32>,
    scope: Scope,
    channel: Option<HexBytes32>,
    time_ms: u64,
    data: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct PublicBuildIn {
    genesis: HexBytes32,
    author: Option<HexBytes32>,
    space: HexBytes32,
    channel_id: u16,
    time_ms: u64,
    data: String,
}

#[derive(Deserialize)]
#[serde(tag = "kind", rename_all = "camelCase")]
enum ModActionIn {
    Remove { target: HexBytes32 },
    Ban { account: HexBytes32, active: bool },
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct ModBuildIn {
    genesis: HexBytes32,
    moderator: Option<HexBytes32>,
    space: HexBytes32,
    time_ms: u64,
    action: ModActionIn,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct ModOpenIn {
    genesis: HexBytes32,
    raw: String,
    space: HexBytes32,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct DmBuildIn {
    genesis: HexBytes32,
    author: Option<HexBytes32>,
    recipient: HexBytes32,
    time_ms: u64,
    data: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct DmOpenIn {
    genesis: HexBytes32,
    raw: String,
    recipient: Option<HexBytes32>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct GroupBuildIn {
    genesis: HexBytes32,
    author: Option<HexBytes32>,
    group_key: HexBytes32,
    time_ms: u64,
    data: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct GroupOpenIn {
    genesis: HexBytes32,
    group_key: HexBytes32,
    raw: String,
}

#[derive(Deserialize)]
#[serde(tag = "kind", rename_all = "camelCase")]
enum DeriveTopicIn {
    Slot {
        name: String,
    },
    Profile {
        genesis: HexBytes32,
        account: HexBytes32,
    },
    SelfRecord {
        genesis: HexBytes32,
        account: HexBytes32,
    },
    SpaceMeta {
        genesis: HexBytes32,
        space: HexBytes32,
    },
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct SelfRecordBuildIn {
    genesis: HexBytes32,
    author: Option<HexBytes32>,
    slot: HexBytes32,
    time_ms: u64,
    data: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct SelfRecordOpenIn {
    genesis: HexBytes32,
    raw: String,
    slot: Option<HexBytes32>,
}

fn dispatch(
    operation: &str,
    input: &str,
    signer: Option<&WalletKeypair>,
) -> Result<Value, BridgeErr> {
    match operation {
        "derive.dm_topic" => {
            let p: DmTopicIn = parse(input)?;
            Ok(json!({ "topic": hex_encode(&dm_topic(&p.genesis.0, &p.recipient.0)) }))
        }
        "group.create" => {
            let p: GenesisIn = parse(input)?;
            let mut key = [0u8; 32];
            OsRng.fill_bytes(&mut key);
            Ok(json!({
                "groupKey": hex_encode(&key),
                "topic": hex_encode(&group_topic(&p.genesis.0, &key)),
            }))
        }
        "group.topic" => {
            let p: GroupTopicIn = parse(input)?;
            Ok(json!({ "topic": hex_encode(&group_topic(&p.genesis.0, &p.group_key.0)) }))
        }
        "statement.sign_raw" => {
            let p: SignRawIn = parse(input)?;
            let wallet = wallet_key(p.genesis, signer)?;
            let author: AccountId = p.author.map_or_else(|| wallet.public(), |a| a.0);
            let ch: Option<Channel> = p.channel.map(|c| c.0);
            let verified = sign_statement(
                &wallet,
                author,
                p.scope,
                ch,
                p.time_ms,
                hex_decode(&p.data)?,
            )
            .map_err(map_err)?;
            Ok(built_json(&verified, None))
        }
        "statement.verify" => {
            let p: VerifyIn = parse(input)?;
            let raw = hex_decode(&p.raw)?;
            let verified = decode_and_verify(&p.genesis.0, &raw).map_err(map_err)?;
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
            let p: PublicBuildIn = parse(input)?;
            let wallet = wallet_key(p.genesis, signer)?;
            let author = p.author.map_or_else(|| wallet.public(), |a| a.0);
            let verified = build_public_message(
                &wallet,
                author,
                p.space.0,
                p.channel_id,
                p.time_ms,
                hex_decode(&p.data)?,
            )
            .map_err(map_err)?;
            Ok(built_json(&verified, None))
        }
        "public.build_mod_action" => {
            let p: ModBuildIn = parse(input)?;
            let wallet = wallet_key(p.genesis, signer)?;
            let moderator = p.moderator.map_or_else(|| wallet.public(), |a| a.0);
            let action = match p.action {
                ModActionIn::Remove { target } => ModAction::Remove { target: target.0 },
                ModActionIn::Ban { account, active } => ModAction::Ban {
                    account: account.0,
                    active,
                },
            };
            let verified =
                build_public_mod_action(&wallet, moderator, p.space.0, p.time_ms, &action)
                    .map_err(map_err)?;
            Ok(built_json(&verified, None))
        }
        "public.open_mod_action" => {
            let p: ModOpenIn = parse(input)?;
            let raw = hex_decode(&p.raw)?;
            let verified = decode_and_verify(&p.genesis.0, &raw).map_err(map_err)?;
            let space: SpaceId = p.space.0;
            let action = open_public_mod_action(&space, &verified).map_err(map_err)?;
            let action_json = match action {
                ModAction::Remove { target } => {
                    json!({ "kind": "remove", "target": hex_encode(&target) })
                }
                ModAction::Ban { account, active } => {
                    json!({ "kind": "ban", "account": hex_encode(&account), "active": active })
                }
            };
            Ok(json!({
                "hash": hex_encode(&Statement::hash_encoded(&raw)),
                "author": hex_encode(&verified.body.author),
                "signer": hex_encode(&verified.signer),
                "time": verified.body.time,
                "action": action_json,
            }))
        }
        "dm.build_message" => {
            let p: DmBuildIn = parse(input)?;
            let wallet = wallet_key(p.genesis, signer)?;
            let author = p.author.map_or_else(|| wallet.public(), |a| a.0);
            let verified = build_dm_message(
                &wallet,
                author,
                p.recipient.0,
                p.time_ms,
                &hex_decode(&p.data)?,
                &mut OsRng,
            )
            .map_err(map_err)?;
            let topic = match verified.body.scope {
                Scope::Private { topic } => Some(topic),
                _ => None,
            };
            Ok(built_json(&verified, topic))
        }
        "dm.open_message" => {
            let p: DmOpenIn = parse(input)?;
            let wallet = wallet_key(p.genesis, signer)?;
            let raw = hex_decode(&p.raw)?;
            let verified = decode_and_verify(&wallet.genesis(), &raw).map_err(map_err)?;
            let recipient = p.recipient.map(|r| r.0);
            let data = open_dm_message(&wallet, recipient.as_ref(), &verified).map_err(map_err)?;
            Ok(opened_json(&raw, &verified, &data))
        }
        "group.build_message" => {
            let p: GroupBuildIn = parse(input)?;
            let wallet = wallet_key(p.genesis, signer)?;
            let author = p.author.map_or_else(|| wallet.public(), |a| a.0);
            let verified = build_group_message(
                &wallet,
                author,
                &p.group_key.0,
                p.time_ms,
                &hex_decode(&p.data)?,
                &mut OsRng,
            )
            .map_err(map_err)?;
            let topic = match verified.body.scope {
                Scope::Private { topic } => Some(topic),
                _ => None,
            };
            Ok(built_json(&verified, topic))
        }
        "group.open_message" => {
            let p: GroupOpenIn = parse(input)?;
            let raw = hex_decode(&p.raw)?;
            let verified = decode_and_verify(&p.genesis.0, &raw).map_err(map_err)?;
            let data =
                open_group_message(&p.genesis.0, &p.group_key.0, &verified).map_err(map_err)?;
            Ok(opened_json(&raw, &verified, &data))
        }
        "derive.topic" => {
            let p: DeriveTopicIn = parse(input)?;
            let bytes = match p {
                DeriveTopicIn::Slot { name } => slot_id(&name),
                DeriveTopicIn::Profile { genesis, account } => {
                    profile_topic(&genesis.0, &account.0)
                }
                DeriveTopicIn::SelfRecord { genesis, account } => {
                    self_record_topic(&genesis.0, &account.0)
                }
                DeriveTopicIn::SpaceMeta { genesis, space } => {
                    space_meta_topic(&genesis.0, &space.0)
                }
            };
            Ok(json!({ "hash": hex_encode(&bytes) }))
        }
        "record.build_self" => {
            let p: SelfRecordBuildIn = parse(input)?;
            let wallet = wallet_key(p.genesis, signer)?;
            let author = p.author.map_or_else(|| wallet.public(), |a| a.0);
            let verified = build_self_record(
                &wallet,
                author,
                p.slot.0,
                p.time_ms,
                &hex_decode(&p.data)?,
                &mut OsRng,
            )
            .map_err(map_err)?;
            let topic = match verified.body.scope {
                Scope::Private { topic } => Some(topic),
                _ => None,
            };
            Ok(built_json(&verified, topic))
        }
        "record.open_self" => {
            let p: SelfRecordOpenIn = parse(input)?;
            let wallet = wallet_key(p.genesis, signer)?;
            let raw = hex_decode(&p.raw)?;
            let verified = decode_and_verify(&wallet.genesis(), &raw).map_err(map_err)?;
            let expected_slot = p.slot.map(|s| s.0);
            let data =
                open_self_record(&wallet, expected_slot.as_ref(), &verified).map_err(map_err)?;
            let mut v = opened_json(&raw, &verified, &data);
            if let (Some(obj), Some(ch)) = (v.as_object_mut(), verified.body.channel) {
                obj.insert("channel".to_owned(), Value::String(hex_encode(&ch)));
            }
            Ok(v)
        }
        other => Err((
            "unknown_operation",
            format!("unknown messaging operation '{other}'"),
        )),
    }
}

/// Versioned JSON bridge entry point exposed by PyO3, N-API, and WASM bindings.
pub fn dispatch_json(operation: &str, input: &str, signer: Option<&WalletKeypair>) -> String {
    match dispatch(operation, input, signer) {
        Ok(value) => json!({ "version": 1, "value": value }).to_string(),
        Err((kind, message)) => {
            json!({ "version": 1, "error": { "kind": kind, "message": message } }).to_string()
        }
    }
}
