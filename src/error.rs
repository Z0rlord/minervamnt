use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::Json;
use serde_json::json;

#[derive(Debug, thiserror::Error)]
pub enum MintError {
    #[error("quote not found: {0}")]
    QuoteNotFound(String),

    #[error("quote not paid: {0}")]
    QuoteNotPaid(String),

    #[error("quote already issued: {0}")]
    QuoteAlreadyIssued(String),

    #[error("token already spent")]
    TokenAlreadySpent,

    #[error("transaction unbalanced: inputs {inputs} != outputs {outputs}")]
    Unbalanced { inputs: u64, outputs: u64 },

    #[error("insufficient VTXO liquidity: needed {needed_msat} msat")]
    InsufficientLiquidity { needed_msat: u64 },

    #[error("token mapping not found: {0}")]
    MappingNotFound(String),

    #[error("keyset not found: {0}")]
    KeysetNotFound(String),

    #[error("ark client error: {0}")]
    Ark(String),

    /// The Lightning payout definitively failed on the Ark side (the wallet
    /// observed a terminal "failed" state). Distinct from [`MintError::Ark`],
    /// which covers timeouts and ambiguous transport errors where the payout
    /// outcome is unknown.
    #[error("lightning payout definitively failed: {0}")]
    PaymentFailed(String),

    /// The wallet answered, but incoherently (a preimage that does not match
    /// the payment hash, or a failure report after a success signal). The
    /// payout outcome is unknown; unlike a transport error this is an
    /// answer, so polling fallbacks must not keep second-guessing it.
    #[error("lightning payout outcome unknown: {0}")]
    PayoutUnknown(String),

    #[error("database error: {0}")]
    Database(#[from] rusqlite::Error),

    #[error("invalid request: {0}")]
    InvalidRequest(String),

    /// NUT-21: the endpoint is protected and no CAT was presented.
    #[error("endpoint requires clear auth")]
    ClearAuthRequired,

    /// NUT-21: the presented CAT failed verification.
    #[error("clear authentication failed: {0}")]
    ClearAuthFailed(String),

    /// NUT-20: the quote is locked to a pubkey and the mint request carried
    /// no valid signature (error 20008).
    #[error("mint quote locked to pubkey but no valid signature provided")]
    MintQuoteSignatureInvalid,

    /// NUT-20: the quote requires a valid pubkey (error 20009).
    #[error("mint quote requires pubkey but none given or invalid pubkey")]
    MintQuotePubkeyInvalid,
}

impl MintError {
    fn status(&self) -> StatusCode {
        match self {
            MintError::QuoteNotFound(_)
            | MintError::MappingNotFound(_)
            | MintError::KeysetNotFound(_) => StatusCode::NOT_FOUND,
            MintError::Ark(_) | MintError::PayoutUnknown(_) | MintError::Database(_) => {
                StatusCode::INTERNAL_SERVER_ERROR
            }
            MintError::PaymentFailed(_) => StatusCode::BAD_GATEWAY,
            MintError::ClearAuthRequired | MintError::ClearAuthFailed(_) => {
                StatusCode::UNAUTHORIZED
            }
            MintError::InsufficientLiquidity { .. } => StatusCode::SERVICE_UNAVAILABLE,
            _ => StatusCode::BAD_REQUEST,
        }
    }

    /// Cashu error codes are integers per NUT error conventions; we use a
    /// coarse mapping for the scaffold.
    fn code(&self) -> u16 {
        match self {
            // 12001 = keyset not found per Cashu NUT error codes.
            MintError::KeysetNotFound(_) => 12001,
            MintError::TokenAlreadySpent => 11001,
            MintError::Unbalanced { .. } => 11002,
            MintError::QuoteNotPaid(_) => 20001,
            MintError::QuoteAlreadyIssued(_) => 20002,
            MintError::ClearAuthRequired => 30001,
            MintError::ClearAuthFailed(_) => 30002,
            MintError::MintQuoteSignatureInvalid => 20008,
            MintError::MintQuotePubkeyInvalid => 20009,
            _ => 10000,
        }
    }
}

impl IntoResponse for MintError {
    fn into_response(self) -> Response {
        let body = json!({
            "detail": self.to_string(),
            "code": self.code(),
        });
        (self.status(), Json(body)).into_response()
    }
}

pub type Result<T> = std::result::Result<T, MintError>;
