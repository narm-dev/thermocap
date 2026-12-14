use thiserror::Error;

#[derive(Debug, Error)]
pub enum SmcError {
    #[error("AppleSMC IOKit service not found")]
    ServiceNotFound,

    #[error("Failed to open AppleSMC connection (kern_return={0})")]
    OpenFailed(i32),

    #[error("SMC call failed for '{key}' (kern_return={kern_return}, smc_result={smc_result})")]
    CallFailed {
        key: String,
        kern_return: i32,
        smc_result: u8,
    },

    #[error("Invalid 4-char SMC key: {0}")]
    InvalidKey(String),

    #[error("Unsupported SMC data type '{data_type}' for key '{key}'")]
    UnsupportedType { key: String, data_type: String },

    #[error("Root privileges required to write SMC fan keys. Run: sudo thcap setup")]
    RootRequired,

    #[error("This Mac has no cooling fans (FNum=0, e.g. MacBook Air). Temperature monitoring still works via 'status'.")]
    NoFans,

    #[error("Timed out switching fan to manual mode ({0})")]
    UnlockTimeout(String),

    #[error("AppleSMC is only supported on macOS")]
    UnsupportedPlatform,
}

#[derive(Debug, Error)]
pub enum ThermocapError {
    #[error("{0}")]
    Smc(#[from] SmcError),

    #[error("{0}")]
    InvalidInput(String),

    #[error("I/O error: {0}")]
    Io(#[from] std::io::Error),

    #[error("JSON error: {0}")]
    Json(#[from] serde_json::Error),

    #[error("{0}")]
    Setup(String),

    #[error("{0}")]
    Other(String),
}

pub type Result<T> = std::result::Result<T, ThermocapError>;
