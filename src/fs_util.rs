use std::path::Path;

use crate::error::WalError;

#[cfg(unix)]
pub(crate) fn sync_dir(dir: &Path) -> Result<(), WalError> {
    std::fs::File::open(dir)?.sync_all()?;

    Ok(())
}

#[cfg(not(unix))]
pub(crate) fn sync_dir(_dir: &Path) -> Result<(), WalError> {
    Ok(())
}
