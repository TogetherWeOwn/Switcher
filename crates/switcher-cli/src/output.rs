use serde_json::Value;

fn field(value: &Value) -> String {
    match value {
        Value::String(text) => text.escape_default().to_string(),
        Value::Null => "-".into(),
        other => other.to_string(),
    }
}

pub fn print(cmd: &str, value: &Value, json: bool) {
    if json {
        println!("{value}");
    } else if cmd == "status" || cmd == "accounts" {
        let accounts = if cmd == "status" {
            &value["accounts"]
        } else {
            value
        };
        println!(
            "{:<10} {:<32} {:<10} {:<7} {:<10} EMAIL",
            "PROVIDER", "ID", "STATE", "RESERVE", "ENDS"
        );
        for a in accounts.as_array().into_iter().flatten() {
            let state = if a["inactive"] == true {
                "inactive"
            } else if a["active"] == true {
                "active"
            } else {
                "ready"
            };
            println!(
                "{:<10} {:<32} {:<10} {:<7} {:<10} {}",
                field(&a["provider"]),
                field(&a["id"]),
                state,
                field(&a["reserve_limit"]),
                field(&a["end_date"]),
                field(&a["email"])
            );
        }
    } else if let Some(providers) = value.as_array() {
        for p in providers {
            println!(
                "{:<14} {}",
                field(&p["id"]),
                if p["hidden"] == true {
                    "hidden"
                } else {
                    "visible"
                }
            );
        }
    } else if let Some(fields) = value.as_object() {
        for (key, value) in fields {
            println!("{key:<20} {}", field(value))
        }
    } else if let Some(text) = value.as_str() {
        println!("{text}");
    }
}
