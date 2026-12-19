//! Check local configuration without opening the keyring, contacting a provider or starting tools.
use super::{Kind, Result, Storage};
use crate::{config::SettingsManager, model_catalog::ModelSource};

pub(super) fn check() -> Result<()> {
    eprintln!(
        "Sawyer {} · {} {} · offline diagnostics",
        env!("CARGO_PKG_VERSION"),
        std::env::consts::OS,
        std::env::consts::ARCH
    );
    let cwd = std::env::current_dir().map_err(|_| "Cannot read the working directory.")?;
    let settings = SettingsManager::load(&cwd);
    if !settings.errors().is_empty() {
        // Parse errors can include settings values. Do not copy them into a support report.
        return Err("Check your user and project settings.json files for invalid settings.".into());
    }
    let source = ModelSource::select(
        false,
        None,
        settings.provider_profile.as_ref(),
        None,
        settings.settings().default_api.as_deref(),
    )?;
    match &source {
        ModelSource::Direct(_) => {
            eprintln!("Source: user providerProfile (takes precedence over standalone accounts).");
        }
        ModelSource::Account(account) => {
            eprintln!("Source: standalone {} account.", account.kind.label());
            eprintln!("Billing: {}.", account.kind.billing());
            eprintln!("Protocol: {}.", account.api());
            match account.storage {
                Storage::SignedOut => return Err("Signed out. Run `sawyer login`.".into()),
                Storage::File => eprintln!("Warning: credential storage is a plaintext file."),
                Storage::Keyring => eprintln!("Credential storage: system keyring (not opened)."),
                Storage::Environment | Storage::Anonymous => {}
            }
            if account.kind != Kind::Local {
                eprintln!("For online model discovery, run `sawyer auth doctor`.");
            }
        }
        ModelSource::Catalog(_) => return Err("Check the catalog in your host session.".into()),
    }
    if let Some(key) = source.key_env() {
        if !std::env::var(key).is_ok_and(|value| !value.trim().is_empty()) {
            return Err("The configured API key environment variable is missing or empty.".into());
        }
        eprintln!("API key environment variable: present.");
    }
    eprintln!("Local configuration checked. No provider request sent.");
    Ok(())
}
