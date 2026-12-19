//! Terminal provider setup. Store connection settings, never the API key.
use crate::{args::Opts, config::paths, provider_profile::DirectProfile};
use serde_json::Value;
use std::{
    io::{self, IsTerminal, Write},
    process::ExitCode,
};

pub(crate) fn run(opts: &Opts) -> ExitCode {
    match setup(opts) {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("sawyer: {e}");
            ExitCode::from(2)
        }
    }
}
fn setup(opts: &Opts) -> Result<(), String> {
    if !io::stdin().is_terminal() {
        return Err("provider setup requires an interactive terminal".into());
    }
    if opts.model_catalog_url.is_some()
        || (!opts.direct_provider && std::env::var_os("SAWYER_MODEL_CATALOG_URL").is_some())
    {
        return Err(
            "configure the model catalog and its credentials in the editor launch environment"
                .into(),
        );
    }
    let path = paths::global_settings_path();
    eprintln!("Provider setup for {}. Enter one providerProfile JSON object. Use apiKeyEnv to name a credential variable. Do not enter an API key. Press Enter to cancel.",path.display());
    let mut line = String::new();
    io::stdin()
        .read_line(&mut line)
        .map_err(|e| e.to_string())?;
    let profile: Value =
        serde_json::from_str(&line).map_err(|_| "no valid provider profile supplied")?;
    let parsed = DirectProfile::parse(&profile, opts.api.as_deref())?;
    if let Some(k) = &parsed.key_env {
        if std::env::var(k).map_or(true, |s| s.is_empty()) {
            return Err(format!(
                "set {k} in the editor launch environment before setup"
            ));
        }
    }
    if parsed.model.api.is_empty() {
        return Err("the profile must select an API".into());
    }
    eprintln!(
        "Save the profile for model {}? Type SAVE to continue.",
        parsed.model.id
    );
    line.clear();
    io::stdin()
        .read_line(&mut line)
        .map_err(|e| e.to_string())?;
    if line.trim() != "SAVE" {
        return Err("setup cancelled".into());
    }
    let mut settings = match std::fs::read(&path) {
        Ok(bytes) => {
            serde_json::from_slice::<Value>(&bytes).map_err(|_| "invalid settings file")?
        }
        Err(e) if e.kind() == io::ErrorKind::NotFound => serde_json::json!({}),
        Err(e) => return Err(e.to_string()),
    };
    settings
        .as_object_mut()
        .ok_or("settings must be a JSON object")?
        .insert("providerProfile".into(), profile);
    let dir = path.parent().ok_or("invalid settings path")?;
    std::fs::create_dir_all(dir).map_err(|e| e.to_string())?;
    let mut temp = tempfile::NamedTempFile::new_in(dir).map_err(|e| e.to_string())?;
    serde_json::to_writer_pretty(&mut temp, &settings).map_err(|e| e.to_string())?;
    temp.write_all(b"\n").map_err(|e| e.to_string())?;
    temp.persist(path).map_err(|e| e.error.to_string())?;
    Ok(())
}
