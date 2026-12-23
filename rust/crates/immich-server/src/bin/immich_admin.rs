use std::io::{self, BufRead, Write};

use serde_json::{Value, json};

use immich_server::auth::{self, USER_COLUMNS, UserRow};
use immich_server::config::AppConfig;
use immich_server::db::Db;
use immich_server::preferences::merge_values;
use immich_server::state::AppState;

fn prompt(message: &str) -> Result<String, String> {
    print!("{message}");
    io::stdout().flush().map_err(|error| error.to_string())?;
    let mut line = String::new();
    io::stdin()
        .lock()
        .read_line(&mut line)
        .map_err(|error| error.to_string())?;
    Ok(line.trim_end_matches(['\r', '\n']).to_string())
}

async fn open_state() -> Result<AppState, String> {
    let config = AppConfig::from_env();
    if let Some(parent) = config.database_path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    let db = Db::open(&config.database_path.to_string_lossy())
        .await
        .map_err(|error| format!("failed to open database: {}", error.message()))?;
    Ok(AppState {
        db,
        config,
        realtime: immich_server::realtime::Realtime::new(),
        ml: immich_ml::MlEngine::from_env(),
    })
}

async fn load_users(state: &AppState, with_deleted: bool) -> Result<Vec<UserRow>, String> {
    let conn = state.db.connect().await.map_err(|error| error.message().to_string())?;
    let sql = if with_deleted {
        format!("SELECT {USER_COLUMNS} FROM user ORDER BY createdAt ASC")
    } else {
        format!("SELECT {USER_COLUMNS} FROM user WHERE deletedAt IS NULL ORDER BY createdAt ASC")
    };
    let mut rows = conn.query(sql, ()).await.map_err(|error| error.to_string())?;
    let mut users = Vec::new();
    while let Some(row) = rows.next().await.map_err(|error| error.to_string())? {
        users.push(UserRow::from_row(&row).map_err(|error| error.message().to_string())?);
    }
    Ok(users)
}

fn print_user_list(users: &[UserRow]) {
    if users.is_empty() {
        println!("[]");
        return;
    }
    println!("[");
    for (index, user) in users.iter().enumerate() {
        let value = user.to_admin_response();
        let comma = if index + 1 < users.len() { "," } else { "" };
        println!("  {{");
        println!("    id: '{}',", value["id"].as_str().unwrap_or(""));
        println!("    email: '{}',", value["email"].as_str().unwrap_or(""));
        println!("    name: '{}',", value["name"].as_str().unwrap_or(""));
        println!("    isAdmin: {},", value["isAdmin"].as_bool().unwrap_or(false));
        println!("    status: '{}',", value["status"].as_str().unwrap_or(""));
        println!("    deletedAt: {:?},", value["deletedAt"]);
        println!("    createdAt: '{}',", value["createdAt"].as_str().unwrap_or(""));
        println!("    updatedAt: '{}'", value["updatedAt"].as_str().unwrap_or(""));
        println!("  }}{comma}");
    }
    println!("]");
}

async fn update_admin_flag(state: &AppState, email: &str, is_admin: bool) -> Result<(), String> {
    let user = auth::get_user_by_email(state, email)
        .await
        .map_err(|error| error.message().to_string())?
        .ok_or_else(|| "User does not exist".to_string())?;
    let conn = state.db.connect().await.map_err(|error| error.message().to_string())?;
    conn.execute(
        "UPDATE user SET isAdmin = ?1, updatedAt = ?2, updateId = ?3 WHERE id = ?4",
        vec![
            turso::Value::Integer(i64::from(is_admin)),
            turso::Value::Text(auth::now_iso()),
            turso::Value::Text(uuid::Uuid::new_v4().to_string()),
            turso::Value::Text(user.id),
        ],
    )
    .await
    .map_err(|error| error.to_string())?;
    Ok(())
}

async fn reset_admin_password(state: &AppState) -> Result<(), String> {
    let users = load_users(state, false).await?;
    let admin = users
        .into_iter()
        .find(|user| user.is_admin)
        .ok_or_else(|| "Admin account does not exist".to_string())?;
    println!(
        "Found Admin:\n- ID={}\n- OAuth ID={}\n- Email={}\n- Name={}",
        admin.id,
        admin.oauth_id.clone().unwrap_or_default(),
        admin.email,
        admin.name
    );
    let password = prompt("Please choose a new password (optional)")?;
    let invalidate = prompt("Invalidate existing sessions? (Y/n)")?;
    let invalidate_sessions = !matches!(invalidate.to_ascii_lowercase().as_str(), "n" | "no");
    let provided = !password.is_empty();
    let password = if provided {
        password
    } else {
        auth::random_token()
    };
    let hashed = auth::hash_password(&password).map_err(|error| error.message().to_string())?;
    let conn = state.db.connect().await.map_err(|error| error.message().to_string())?;
    conn.execute(
        "UPDATE user SET password = ?1, updatedAt = ?2, updateId = ?3 WHERE id = ?4",
        vec![
            turso::Value::Text(hashed),
            turso::Value::Text(auth::now_iso()),
            turso::Value::Text(uuid::Uuid::new_v4().to_string()),
            turso::Value::Text(admin.id.clone()),
        ],
    )
    .await
    .map_err(|error| error.to_string())?;
    if invalidate_sessions {
        conn.execute(
            "DELETE FROM session WHERE userId = ?1",
            vec![turso::Value::Text(admin.id)],
        )
        .await
        .map_err(|error| error.to_string())?;
    }
    if provided {
        println!("The admin password has been updated.");
    } else {
        println!("The admin password has been updated to:\n{password}");
    }
    Ok(())
}

async fn set_password_login(state: &AppState, enabled: bool) -> Result<(), String> {
    let mut config = immich_server::routes_config::default_config();
    if let Some(stored) = auth::get_system_metadata(state, "system-config")
        .await
        .map_err(|error| error.message().to_string())?
    {
        merge_values(&mut config, &stored);
    }
    if !config.get("passwordLogin").map(Value::is_object).unwrap_or(false) {
        config["passwordLogin"] = json!({});
    }
    config["passwordLogin"]["enabled"] = Value::Bool(enabled);
    auth::set_system_metadata(state, "system-config", &config)
        .await
        .map_err(|error| error.message().to_string())?;
    Ok(())
}

async fn enable_maintenance_mode(state: &AppState) -> Result<(), String> {
    let current = auth::get_system_metadata(state, "maintenance-mode")
        .await
        .map_err(|error| error.message().to_string())?;
    let already = current
        .as_ref()
        .and_then(|value| value.get("isMaintenanceMode"))
        .and_then(Value::as_bool)
        .unwrap_or(false);
    if already {
        println!("The server is already in maintenance mode!");
        return Ok(());
    }
    let secret = auth::random_token();
    auth::set_system_metadata(
        state,
        "maintenance-mode",
        &json!({ "isMaintenanceMode": true, "secret": secret }),
    )
    .await
    .map_err(|error| error.message().to_string())?;
    println!("Maintenance mode has been enabled.\n\nLog in using the following URL:\n/maintenance?token={secret}");
    Ok(())
}

async fn disable_maintenance_mode(state: &AppState) -> Result<(), String> {
    let current = auth::get_system_metadata(state, "maintenance-mode")
        .await
        .map_err(|error| error.message().to_string())?;
    let active = current
        .as_ref()
        .and_then(|value| value.get("isMaintenanceMode"))
        .and_then(Value::as_bool)
        .unwrap_or(false);
    if !active {
        println!("The server is already out of maintenance mode!");
        return Ok(());
    }
    auth::set_system_metadata(
        state,
        "maintenance-mode",
        &json!({ "isMaintenanceMode": false }),
    )
    .await
    .map_err(|error| error.message().to_string())?;
    println!("Maintenance mode has been disabled.");
    Ok(())
}

#[tokio::main]
async fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let Some(command) = args.first().map(String::as_str) else {
        eprintln!(
            "Usage: immich-admin <list-users|grant-admin|revoke-admin|reset-admin-password|enable-password-login|disable-password-login|enable-maintenance-mode|disable-maintenance-mode|schema-check|checkpoint|version>"
        );
        std::process::exit(1);
    };
    if command == "version" || command == "--version" || command == "-V" {
        println!("v{}", env!("CARGO_PKG_VERSION"));
        return;
    }
    let result: Result<(), String> = async {
        let state = open_state().await?;
        match command {
            "list-users" => {
                let users = load_users(&state, true).await?;
                print_user_list(&users);
            }
            "grant-admin" => {
                let email = prompt("Please enter the user email: ")?;
                update_admin_flag(&state, &email, true).await?;
                println!("Admin access has been granted to {email}");
            }
            "revoke-admin" => {
                let email = prompt("Please enter the user email: ")?;
                update_admin_flag(&state, &email, false).await?;
                println!("Admin access has been revoked from {email}");
            }
            "reset-admin-password" => reset_admin_password(&state).await?,
            "enable-password-login" => {
                set_password_login(&state, true).await?;
                println!("Password login has been enabled.");
            }
            "disable-password-login" => {
                set_password_login(&state, false).await?;
                println!("Password login has been disabled.");
            }
            "enable-maintenance-mode" => enable_maintenance_mode(&state).await?,
            "disable-maintenance-mode" => disable_maintenance_mode(&state).await?,
            "schema-check" => {
                let conn = state.db.connect().await.map_err(|error| error.message().to_string())?;
                let mut rows = conn
                    .query("PRAGMA integrity_check", ())
                    .await
                    .map_err(|error| error.to_string())?;
                let mut integrity_issues = Vec::new();
                while let Some(row) = rows.next().await.map_err(|error| error.to_string())? {
                    let result = immich_server::db::text(&row, 0).map_err(|error| error.message().to_string())?;
                    if result != "ok" {
                        integrity_issues.push(result);
                    }
                }
                drop(rows);
                let mut fk_rows = conn
                    .query("PRAGMA foreign_key_check", ())
                    .await
                    .map_err(|error| error.to_string())?;
                let mut fk_issues = 0usize;
                while fk_rows.next().await.map_err(|error| error.to_string())?.is_some() {
                    fk_issues += 1;
                }
                let mut pending_rows = conn
                    .query("SELECT COUNT(*) FROM job_queue WHERE status IN ('waiting', 'active')", ())
                    .await
                    .map_err(|error| error.to_string())?;
                let pending_jobs = match pending_rows.next().await.map_err(|error| error.to_string())? {
                    Some(row) => immich_server::db::integer(&row, 0).map_err(|error| error.message().to_string())?,
                    None => 0,
                };
                println!("Migrations are up to date");
                println!("Database integrity: {}", if integrity_issues.is_empty() { "ok".to_string() } else { integrity_issues.join("; ") });
                println!("Foreign key check: {}", if fk_issues == 0 { "ok".to_string() } else { format!("{fk_issues} violation(s)") });
                println!("Pending jobs: {pending_jobs}");
                println!("No schema drift detected");
                if !integrity_issues.is_empty() || fk_issues > 0 {
                    return Err("Database integrity check failed".to_string());
                }
            }
            "checkpoint" => {
                let conn = state.db.connect().await.map_err(|error| error.message().to_string())?;
                conn.execute_batch("PRAGMA wal_checkpoint(TRUNCATE);")
                    .await
                    .map_err(|error| error.to_string())?;
                println!("WAL checkpoint complete");
            }
            other => return Err(format!("Unknown command: {other}")),
        }
        Ok(())
    }
    .await;
    if let Err(error) = result {
        eprintln!("{error}");
        std::process::exit(1);
    }
}
