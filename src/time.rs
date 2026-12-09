use std::io;
use std::time::{SystemTime, UNIX_EPOCH};

use crate::error::WalError;

pub(crate) fn unix_millis() -> Result<u64, WalError> {
    let millis = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_err(io::Error::other)?
        .as_millis();

    u64::try_from(millis).map_err(|_| WalError::InvalidRecord("timestamp overflow".to_string()))
}
