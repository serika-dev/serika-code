//! `connectors.*` requests: the gallery, sign-in, per-tool switches, custom servers and
//! importing servers from other apps. Answers carry the same list as `mcp.list`.

use std::sync::{Arc, LazyLock, Mutex};

use serde_json::{json, Value};
use serika_runtime::connectors::{self, CustomServer};
use serika_runtime::mcp_hub::{self, ServerEntry, ServerStatus};

use super::{mcp_list, text, Host};

/// Servers signing in right now, so a second click does not start a second flow.
static SIGNING_IN: LazyLock<Mutex<Vec<String>>> = LazyLock::new(Default::default);

pub(super) fn signing_in(name: &str) -> bool {
    SIGNING_IN.lock().unwrap_or_else(|e| e.into_inner()).iter().any(|n| n == name)
}

/// Extra fields of one server in `mcp.list`: the connector it came from, how it signs in,
/// and every tool with its risk and switch.
pub(super) fn describe(entry: &ServerEntry, status: &ServerStatus) -> Value {
    let catalog = entry.connector.as_deref().and_then(connectors::catalog_entry);
    let signed_in = entry.url().map(|u| serika_runtime::mcp_oauth::signed_in(&entry.data_dir, &entry.name, u)).unwrap_or(false);
    let auth = if signing_in(&entry.name) {
        "signing-in"
    } else if !entry.secret_headers.is_empty() {
        "token"
    } else if signed_in {
        "oauth"
    } else if status.state == "auth" {
        "needed"
    } else {
        "none"
    };
    let tools: Vec<Value> = status
        .tools
        .iter()
        .map(|t| json!({"name": t.name, "description": t.description, "risk": t.risk, "enabled": entry.tool_enabled(&t.name)}))
        .collect();
    let issuer = serika_runtime::mcp_oauth::grant(&entry.data_dir, &entry.name).map(|g| g.issuer).unwrap_or_default();
    json!({
        "connector": entry.connector,
        "title": catalog.as_ref().map(|c| c.name).unwrap_or(entry.name.as_str()),
        "color": catalog.as_ref().map(|c| c.color),
        "auth": auth,
        "signedInTo": if signed_in { issuer } else { String::new() },
        "tools": tools,
        "toolsOff": entry.disabled_tools.len(),
    })
}

/// Start the browser sign-in for `name` in the background. The app opens the address from
/// the `connectorAuth` event; `connectors` tells it when the sign-in ends.
fn start_sign_in(host: &Arc<Host>, name: &str) -> Result<(), String> {
    let runtime = host.runtime.clone();
    let entries = mcp_hub::load_servers(&runtime.paths.data_dir, &host.project());
    let entry = entries.into_iter().find(|e| e.name == name).ok_or_else(|| format!("there is no server called {name}"))?;
    let url = entry.url().map(str::to_string).ok_or_else(|| format!("{name} runs on this computer and needs no sign-in"))?;
    {
        let mut busy = SIGNING_IN.lock().unwrap_or_else(|e| e.into_inner());
        if busy.iter().any(|n| n == name) {
            return Ok(());
        }
        busy.push(name.to_string());
    }
    let host = host.clone();
    let name = name.to_string();
    tokio::spawn(async move {
        let opener = host.clone();
        let label = name.clone();
        let result = serika_runtime::mcp_oauth::sign_in(&runtime.paths.data_dir, &name, &url, &entry.oauth, move |address| {
            opener.emit(&json!({"event": "connectorAuth", "name": label, "url": address}));
        })
        .await;
        SIGNING_IN.lock().unwrap_or_else(|e| e.into_inner()).retain(|n| n != &name);
        match result {
            Ok(_) => {
                let project = host.project();
                let entries = mcp_hub::load_servers(&runtime.paths.data_dir, &project);
                runtime.mcp.restart(&entries, &name, &project).await;
                host.emit(&json!({"event": "connectors", "kind": "signedIn", "name": name}));
            }
            Err(err) => {
                host.emit(&json!({"event": "connectors", "kind": "error", "name": name, "message": err.to_string()}));
            }
        }
    });
    Ok(())
}

pub(super) async fn handle(host: &Arc<Host>, method: &str, params: &Value) -> Result<Value, String> {
    let runtime = &host.runtime;
    let data = &runtime.paths.data_dir;
    match method {
        "connectors.add" => {
            let id = text(params, "id");
            let token = params.get("token").and_then(Value::as_str);
            let auth = connectors::catalog_entry(&id).map(|c| c.auth).unwrap_or("oauth");
            let name = if auth == "client" {
                connectors::add_with_client(data, &id, &text(params, "clientId"), params.get("clientSecret").and_then(Value::as_str))
            } else {
                connectors::add_from_catalog(data, &id, token)
            }
            .map_err(|e| e.to_string())?;
            let oauth = auth != "token";
            if oauth {
                start_sign_in(host, &name)?;
            } else {
                let project = host.project();
                let entries = mcp_hub::load_servers(data, &project);
                runtime.mcp.restart(&entries, &name, &project).await;
            }
            Ok(with_focus(mcp_list(host), &name))
        }
        "connectors.addCustom" => {
            let spec = CustomServer {
                name: text(params, "name"),
                kind: text(params, "kind"),
                command: text(params, "command"),
                env: super::raw(params, "env"),
                url: text(params, "url"),
                auth: text(params, "auth"),
                header: text(params, "header"),
                value: super::raw(params, "value"),
                client_id: text(params, "clientId"),
            };
            let name = connectors::add_custom(data, &spec).map_err(|e| e.to_string())?;
            let project = host.project();
            let entries = mcp_hub::load_servers(data, &project);
            let status = runtime.mcp.restart(&entries, &name, &project).await;
            // A remote server that wants a sign-in: start it now when the user chose OAuth.
            if status.state == "auth" || (spec.auth == "oauth" && status.state != "ready") {
                start_sign_in(host, &name)?;
            }
            Ok(with_focus(mcp_list(host), &name))
        }
        "connectors.signIn" => {
            start_sign_in(host, &text(params, "name"))?;
            Ok(mcp_list(host))
        }
        "connectors.signOut" => {
            let name = text(params, "name");
            serika_runtime::mcp_oauth::sign_out(data, &name);
            let project = host.project();
            let entries = mcp_hub::load_servers(data, &project);
            runtime.mcp.restart(&entries, &name, &project).await;
            Ok(mcp_list(host))
        }
        "connectors.setToken" => {
            // A new token for a token connector (GitHub) or a header server.
            let name = text(params, "name");
            let project = host.project();
            let entries = mcp_hub::load_servers(data, &project);
            let entry = entries.iter().find(|e| e.name == name).ok_or("no such server")?;
            let header = entry.secret_headers.first().cloned().unwrap_or_else(|| "Authorization".into());
            let mut value = super::raw(params, "value").trim().to_string();
            if header.eq_ignore_ascii_case("authorization") && !value.contains(' ') && !value.is_empty() {
                value = format!("Bearer {value}");
            }
            serika_runtime::mcp_oauth::vault_save(&mcp_hub::header_secret_name(&name, &header), &value).map_err(|e| e.to_string())?;
            runtime.mcp.restart(&entries, &name, &project).await;
            Ok(mcp_list(host))
        }
        "connectors.toggleTool" => {
            let enabled = params.get("enabled").and_then(Value::as_bool).unwrap_or(true);
            mcp_hub::set_tool_enabled(data, &text(params, "name"), &text(params, "tool"), enabled).map_err(|e| e.to_string())?;
            // The hub reads switches on the next `ensure`; make it see this one now.
            let project = host.project();
            let entries = mcp_hub::load_servers(data, &project);
            if let Some(entry) = entries.iter().find(|e| e.name == text(params, "name")).filter(|e| e.enabled) {
                runtime.mcp.ensure_some(std::slice::from_ref(entry), &project).await;
            }
            Ok(mcp_list(host))
        }
        "connectors.importScan" => {
            let found = connectors::import_candidates(data, &host.project());
            Ok(json!({"candidates": found}))
        }
        "connectors.import" => {
            let keys: Vec<String> = params
                .get("keys")
                .and_then(Value::as_array)
                .map(|a| a.iter().filter_map(Value::as_str).map(str::to_string).collect())
                .unwrap_or_default();
            let added = connectors::import(data, &host.project(), &keys).map_err(|e| e.to_string())?;
            let mut list = mcp_list(host);
            list["imported"] = json!(added);
            Ok(list)
        }
        other => Err(format!("unknown method {other}")),
    }
}

fn with_focus(mut list: Value, name: &str) -> Value {
    list["focus"] = json!(name);
    list
}
