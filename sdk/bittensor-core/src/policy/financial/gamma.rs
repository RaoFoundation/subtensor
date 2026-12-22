use super::*;

pub(super) fn scaled_units(value: &Value, label: &str) -> Result<u64> {
    u64::try_from(decimal_scaled(value, 1_000_000_000, true, 1000)?)
        .map_err(|_| range(format!("{label} exceeds u64")))
}
fn units(value: &Value) -> Result<u64> {
    scaled_units(value, "gamma amount")
}
fn render(value: u64) -> String {
    let tail = format!("{:09}", value % 1_000_000_000);
    let tail = tail.trim_end_matches('0');
    format!(
        "{}{}{}",
        value / 1_000_000_000,
        if tail.is_empty() { "" } else { "." },
        tail
    )
}
fn present(value: &Value) -> bool {
    !value.is_null()
}
fn own(value: &Value) -> Vec<Value> {
    let hotkey = value["hotkey"].as_str().unwrap_or("");
    if !truth(&value["exists"]) {
        vec![json!(format!(
            "there is no gamma deposit at {hotkey} on this subnet"
        ))]
    } else if !truth(&value["owned"]) {
        vec![json!(format!(
            "the gamma deposit at {hotkey} belongs to another coldkey"
        ))]
    } else {
        vec![]
    }
}

pub(super) fn evaluate(op: &str, input: &Value) -> Result<Value> {
    Ok(match op {
        "burn" => {
            let stake = u64_value(&input["stake"])?;
            let amount = if input["amount"] == "all" {
                u64::MAX
            } else {
                u64_value(&input["amount"])?
            };
            json!({"sent":amount.to_string(), "burned":amount.min(stake).to_string(), "empty":stake==0, "limited":amount>stake, "all":input["amount"]=="all"})
        }
        "nonempty" => json!(truth(&input["exists"]) && u64_value(&input["balance"])? > 0),
        "amount" => {
            if input["value"]
                .as_str()
                .is_some_and(|v| v.trim().eq_ignore_ascii_case("all"))
            {
                if truth(&input["allow_all"]) {
                    json!("all")
                } else {
                    return Err(range("gamma amount does not accept all"));
                }
            } else {
                json!(render(units(&input["value"])?))
            }
        }
        "units" => json!(units(&input["value"])?.to_string()),
        "from_units" => json!(render(u64_value(&input["value"])?)),
        "u64" => json!(u64_value(&input["value"])?.to_string()),
        "minimum" => {
            let tolerance = decimal_ratio(&input["tolerance"], 1000)?;
            if tolerance >= BigRational::from_integer(BigInt::from(1)) {
                return Err(range("rate_tolerance must be in [0, 1)"));
            }
            let value = BigRational::from_integer(BigInt::from(u64_value(&input["quoted"])?))
                * (BigRational::from_integer(BigInt::from(1)) - tolerance);
            json!(value.to_integer().to_string())
        }
        "quote" => {
            let values = array(&input["value"])?;
            if values.len() != 3 {
                return Err(ty("invalid Gamma runtime quote"));
            }
            Value::Array(
                values
                    .iter()
                    .map(|value| u64_value(value).map(|n| json!(n.to_string())))
                    .collect::<Result<_>>()?,
            )
        }
        "arguments" => {
            let op = input["op"]
                .as_str()
                .ok_or_else(|| ty("missing Gamma operation"))?;
            let args = object(&input["args"])?.clone();
            let value = Value::Object(args.clone());
            if op == "move_gamma" {
                if value["origin_hotkey_ss58"] == value["destination_hotkey_ss58"] {
                    return Err(range(
                        "move_gamma: origin and destination hotkeys are the same",
                    ));
                }
                if value["amount_gamma"] != "all" && units(&value["amount_gamma"])? == 0 {
                    return Err(range("move_gamma: amount must be above 0"));
                }
            }
            if matches!(op, "deposit_gamma" | "withdraw_gamma")
                && value["amount_gamma"] != "all"
                && units(&value["amount_gamma"])? == 0
            {
                return Err(range(format!("{op}: the amount must be above 0")));
            }
            if op == "transfer_gamma" && units(&value["amount_gamma"])? < 100_000_000 {
                return Err(range(
                    "transfer_gamma: the amount must be at least 0.1 gamma",
                ));
            }
            if op == "set_gamma_deposit_daily_spend_cap"
                && usize::from(present(&value["daily_spend_cap_gamma"]))
                    + usize::from(truth(&value["remove_cap"]))
                    != 1
            {
                return Err(range("set_gamma_deposit_daily_spend_cap: set exactly one of daily_spend_cap_gamma or remove_cap"));
            }
            if present(&value["daily_spend_cap_gamma"]) {
                let cap = units(&value["daily_spend_cap_gamma"])?;
                if cap > 0 && cap < 100_000_000 {
                    return Err(range("a daily spend cap is zero or at least 0.1 gamma"));
                }
            }
            if op == "spend_gamma" {
                if value["service_hotkey_ss58"]
                    .as_str()
                    .is_none_or(|v| v.trim().is_empty())
                {
                    return Err(ty("spend_gamma: service_hotkey_ss58 must be an address"));
                }
                if units(&value["amount_gamma"])? == 0 {
                    return Err(range("spend_gamma: amount must be above zero"));
                }
            }
            if op == "set_service" {
                let value = value["url"]
                    .as_str()
                    .ok_or_else(|| ty("service url must be a string"))?;
                if value.len() > 256 {
                    return Err(range("service url exceeds 256 UTF-8 bytes"));
                }
                if !value.is_empty() {
                    let parsed = url::Url::parse(value)
                        .map_err(|_| range("service url must be an http(s) URL"))?;
                    if !["http", "https"].contains(&parsed.scheme()) || parsed.host_str().is_none()
                    {
                        return Err(range("service url must be an http(s) URL"));
                    }
                }
            }
            Value::Object(args)
        }
        "own_deposit" => json!(own(input)),
        "new_deposit" => {
            let mut out = vec![];
            let hotkey = input["hotkey"].as_str().unwrap_or("");
            let signer = input["signer"].as_str().unwrap_or("");
            if input["owner_exists"] != false && !truth(&input["owned"]) {
                out.push(json!(if input["owner_exists"].is_null(){format!("cannot verify that {hotkey} is unassociated or owned by {signer}; use a reader with storageExists")}else{format!("the hotkey {hotkey} belongs to another coldkey; use your own or an unassociated hotkey")}));
            }
            if !input["count"].is_null()
                && count(&input["count"])? - i128::from(truth(&input["closes_origin"])) >= 64
            {
                out.push(json!("at most 64 gamma deposits per subnet are allowed"));
            }
            json!(out)
        }
        "mint_flags" => {
            let exists = truth(&input["exists"]);
            let cap_changed =
                present(&input["requested_cap"]) && input["requested_cap"] != input["existing_cap"];
            json!({"wrong_owner":exists&&!truth(&input["owned"]),"wrong_cap":exists&&cap_changed,"overflow":exists&&i128::from(u64_value(&input["balance"])?) + i128::from(u64_value(&input["minted"])?) > ONE})
        }
        "move_flags" => {
            let balance = i128::from(u64_value(&input["balance"])?);
            let requested = i128::from(u64_value(&input["amount"])?);
            let moved = requested.min(balance);
            json!({"moved":moved.to_string(),"empty":truth(&input["origin_exists"])&&balance==0,"closes":truth(&input["origin_exists"])&&moved==balance,"frees_slot":truth(&input["origin_exists"])&&moved==balance&&balance>0,"overflow":truth(&input["destination_exists"])&&i128::from(u64_value(&input["destination_balance"])?) + moved>ONE,"cap_changes":truth(&input["origin_exists"])&&truth(&input["destination_exists"])&&input["origin_cap"]!=input["destination_cap"]})
        }
        "service" => {
            let mut out = vec![];
            if !truth(&input["network"]) {
                out.push(json!(format!(
                    "subnet {} does not exist",
                    text(&input["netuid"])?
                )));
            }
            if !truth(&input["owned"]) {
                out.push(json!(
                    "the dispatch coldkey does not own the service hotkey"
                ));
            }
            if truth(&input["publishing"]) {
                if !truth(&input["registered"]) {
                    out.push(json!("the service hotkey is not registered on this subnet"));
                }
                if !truth(&input["subnet_owner"]) && !truth(&input["permit"]) {
                    out.push(json!(
                        "the service hotkey needs a validator permit or subnet ownership"
                    ));
                }
            }
            json!(out)
        }
        _ => return Err(invalid(format!("unknown Gamma policy operation {op}"))),
    })
}
