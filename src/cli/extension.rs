//! `croft extension`: an extension as a file, for a machine that cannot reach
//! croft's extension index.

use std::path::PathBuf;

use anyhow::{Context, Result};

use super::ExtensionAction;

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
            let config_dir = dir.parent().context("no config folder")?;
            crate::prefs::enable_extension_in(config_dir, &id)?;
            println!("Added '{id}'. A croft that is already open shows it after a restart.");
        }
    }
    Ok(())
}
