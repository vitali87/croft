//! `croft extension`: an extension as a file, for a machine that cannot reach
//! croft's extension index.

use super::*;

/// `croft extension bundle|install`. Each says where the result is.
pub(super) fn extension(action: ExtensionAction) -> Result<()> {
    match action {
        ExtensionAction::Bundle { id, target, output } => {
            eprintln!("Downloading '{id}'");
            let bytes = crate::mcp::bundle::download(&id, target.as_deref())?;
            let output = output.unwrap_or_else(|| PathBuf::from(format!("{id}.croft-extension")));
            std::fs::write(&output, bytes)
                .with_context(|| format!("writing {}", output.display()))?;
            println!(
                "Wrote {}. On the other machine: croft extension install {}",
                output.display(),
                output.file_name().unwrap_or_default().to_string_lossy()
            );
        }
        ExtensionAction::Install { bundle } => {
            let dir = crate::ext_manifest::user_extensions_dir();
            let id = crate::mcp::bundle::install(&bundle, &dir)?;
            enable(&dir, &id)?;
            println!("Added '{id}'. A croft that is already open shows it after a restart.");
        }
    }
    Ok(())
}

/// Adding an extension is asking for it: a disabled state left from an earlier
/// install must not hide it.
fn enable(extensions_dir: &Path, id: &str) -> Result<()> {
    let config_dir = extensions_dir.parent().context("no config folder")?;
    let mut disabled =
        crate::prefs::Prefs::load(&config_dir.join("config.json"))?.disabled_extensions;
    if disabled.remove(id) {
        crate::prefs::save_disabled_extensions_in(config_dir, &disabled)?;
    }
    Ok(())
}
