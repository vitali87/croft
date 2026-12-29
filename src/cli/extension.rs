//! `croft extension`: an extension as a file, for a machine that cannot reach
//! croft's extension index.

use std::path::PathBuf;

use anyhow::{Context, Result};

use super::ExtensionAction;

/// The exit code of an install that was ended: as of a program that was
/// killed, since what it did by then is not known.
const TOO_LONG: i32 = 137;

/// `croft extension bundle|install`. Each says where the result is.
pub(super) fn extension(action: ExtensionAction) -> Result<()> {
    match action {
        ExtensionAction::Bundle { id, target, output } => {
            eprintln!("Downloading '{id}'");
            let bytes = crate::mcp::bundle::download(&id, target.as_deref(), None)?;
            let output = output.unwrap_or_else(|| PathBuf::from(format!("{id}.croft-extension")));
            std::fs::write(&output, bytes)
                .with_context(|| format!("writing {}", output.display()))?;
            println!(
                "Wrote {}. On the other machine: croft extension install {}",
                output.display(),
                output.file_name().unwrap_or_default().to_string_lossy()
            );
        }
        ExtensionAction::Install {
            bundle,
            keep_disabled,
            in_order,
        } => {
            let dir = crate::ext_manifest::user_extensions_dir();
            let install = || crate::mcp::bundle::install(&bundle, &dir, keep_disabled);
            let id = match in_order {
                None => install()?,
                Some(order) => {
                    use crate::mcp::bundle::{INSTALL_LIMIT, WAIT_LIMIT, in_order};
                    in_order(&crate::paths::croft_cache_dir(), &order, WAIT_LIMIT, || {
                        // Whoever sent it is not waiting any more by then.
                        std::thread::spawn(|| {
                            std::thread::sleep(INSTALL_LIMIT);
                            eprintln!("croft: it took too long");
                            std::process::exit(TOO_LONG);
                        });
                        install()
                    })?
                }
            };
            if crate::mcp::catalog::is_disabled(&dir, &id) {
                println!("Added '{id}', but your settings have it disabled.");
            } else {
                println!("Added '{id}'. A croft that is already open shows it after a restart.");
            }
        }
    }
    Ok(())
}
