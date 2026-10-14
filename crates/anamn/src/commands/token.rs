//! `anamn token`: scoped token management (issue #273).

use anamn_core::store::{self, Error, Scope, Store};
use serde_json::json;

use crate::Failure;

/// Create a new scoped token.
pub fn create(
    store: &mut Store,
    name: &str,
    scope_str: &str,
    ttl: Option<&str>,
    window: Option<&str>,
    harness: Option<&str>,
    json: bool,
) -> Result<(), Failure> {
    let scope = Scope::parse(scope_str).ok_or_else(|| {
        Failure::new(Error::Invalid(format!(
            "unknown scope `{scope_str}` (want read|write|admin)"
        )))
    })?;

    // One time convention for the whole CLI: `parse_when` (absolute unix
    // seconds, or a duration from now). The packet's own `--ttl` used to
    // mean seconds-from-now for an all-digit value, which contradicted
    // `--ttl 30d` and its own docs (#273 finding 4).
    let expires_at = match ttl {
        Some(ttl_str) => Some(crate::parse_when(ttl_str).map_err(Failure::new)?),
        None => None,
    };

    let (plaintext, tok) = store
        .token_create(
            name,
            scope,
            expires_at,
            window.map(str::to_string),
            harness.map(str::to_string),
        )
        .map_err(Failure::new)?;

    if json {
        println!(
            "{}",
            json!({
                "ok": true,
                "schema": store::SCHEMA_VERSION,
                "data": {
                    "id": tok.id,
                    "name": tok.name,
                    "token": plaintext,
                    "scope": tok.scope.name(),
                    "expires_at": tok.expires_at,
                    "window": tok.window,
                    "harness": tok.harness,
                    "created_at": tok.created_at,
                }
            })
        );
    } else {
        println!(
            "token created: {plaintext} (name: {}, scope: {})",
            tok.name,
            tok.scope.name()
        );
        println!("Store this token safely; only its hash is kept in the store.");
    }
    Ok(())
}

/// List stored tokens (metadata only; never displays tokens or hashes).
pub fn list(store: &Store, json: bool) -> Result<(), Failure> {
    let tokens = store.token_list().map_err(Failure::new)?;
    if json {
        let items: Vec<_> = tokens
            .iter()
            .map(|t| {
                json!({
                    "id": t.id,
                    "name": t.name,
                    "scope": t.scope.name(),
                    "expires_at": t.expires_at,
                    "window": t.window,
                    "harness": t.harness,
                    "created_at": t.created_at,
                    "last_used_at": t.last_used_at,
                    "revoked_at": t.revoked_at,
                    "revoked": t.is_revoked(),
                })
            })
            .collect();
        println!(
            "{}",
            json!({
                "ok": true,
                "schema": store::SCHEMA_VERSION,
                "data": items,
            })
        );
    } else if tokens.is_empty() {
        println!("no tokens stored");
    } else {
        for t in &tokens {
            let status = if t.is_revoked() { " [REVOKED]" } else { "" };
            println!("{}  {}  scope: {}{}", t.id, t.name, t.scope.name(), status);
        }
    }
    Ok(())
}

/// Revoke a token by name or id.
pub fn revoke(store: &mut Store, name_or_id: &str, json: bool) -> Result<(), Failure> {
    let tok = store.token_revoke(name_or_id).map_err(Failure::new)?;
    if json {
        println!(
            "{}",
            json!({
                "ok": true,
                "schema": store::SCHEMA_VERSION,
                "data": {
                    "id": tok.id,
                    "name": tok.name,
                    "revoked": true,
                    "revoked_at": tok.revoked_at,
                }
            })
        );
    } else {
        println!("token revoked: {} ({})", tok.name, tok.id);
    }
    Ok(())
}

/// Show the token audit log.
pub fn log(store: &Store, json: bool) -> Result<(), Failure> {
    let entries = store.token_log().map_err(Failure::new)?;
    if json {
        let items: Vec<_> = entries
            .iter()
            .map(|e| {
                json!({
                    "id": e.id,
                    "token_id": e.token_id,
                    "name": e.name,
                    "action": e.action,
                    "scope": e.scope,
                    "timestamp": e.timestamp,
                })
            })
            .collect();
        println!(
            "{}",
            json!({
                "ok": true,
                "schema": store::SCHEMA_VERSION,
                "data": items,
            })
        );
    } else if entries.is_empty() {
        println!("no token audit log entries");
    } else {
        for e in &entries {
            println!(
                "[{}] action: {}  name: {}  scope: {}  token_id: {}",
                e.timestamp, e.action, e.name, e.scope, e.token_id
            );
        }
    }
    Ok(())
}
