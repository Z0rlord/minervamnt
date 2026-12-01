//! Core domain types: VTXOs and Cashu NUT wire formats.
//!
//! NUT request/response shapes follow https://github.com/cashubtc/nuts
//! (NUT-00 token formats, NUT-03 swap, NUT-04 mint, NUT-05 melt, NUT-06 info).

use serde::{Deserialize, Serialize};

/// Active mock keyset id (scaffold). Real deployment uses CDK-managed keysets.
pub const KEYSET_ID: &str = "00minerva0mock01";

// ---------------------------------------------------------------------------
// Ark types
// ---------------------------------------------------------------------------

/// A Virtual Transaction Output held with an Ark Service Provider (ASP).
///
/// `branch_tx` / `leaf_tx` are the pre-signed transactions that allow a
/// unilateral exit to L1 without ASP cooperation.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Vtxo {
    /// Unique VTXO identifier (outpoint-style id assigned by the ASP).
    pub id: String,
    /// Amount in millisatoshis.
    pub amount_msat: u64,
    /// Expiry as an absolute block height.
    pub expiry: u64,
    /// Pre-signed branch transaction (hex).
    pub branch_tx: String,
    /// Pre-signed leaf transaction (hex).
    pub leaf_tx: String,
    /// The ASP's public key (hex).
    pub asp_pubkey: String,
    /// Optional V-PACK bundle (hex) for libvpack verification in production.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub vpack_hex: Option<String>,
}

/// Lifecycle status of a VTXO in the inventory.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum VtxoStatus {
    Active,
    Refreshing,
    Spent,
    Exited,
}

impl VtxoStatus {
    pub fn as_str(&self) -> &'static str {
        match self {
            VtxoStatus::Active => "active",
            VtxoStatus::Refreshing => "refreshing",
            VtxoStatus::Spent => "spent",
            VtxoStatus::Exited => "exited",
        }
    }

    pub fn parse(s: &str) -> Option<Self> {
        match s {
            "active" => Some(VtxoStatus::Active),
            "refreshing" => Some(VtxoStatus::Refreshing),
            "spent" => Some(VtxoStatus::Spent),
            "exited" => Some(VtxoStatus::Exited),
            _ => None,
        }
    }
}

// ---------------------------------------------------------------------------
// Cashu NUT-00 primitives
// ---------------------------------------------------------------------------

/// NUT-00 `BlindedMessage`: an output the wallet wants signed.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BlindedMessage {
    /// Amount in the keyset unit (sats).
    pub amount: u64,
    /// Keyset id.
    pub id: String,
    /// Blinded secret point `B_` (33-byte compressed point, hex).
    #[serde(rename = "B_")]
    pub b: String,
}

/// NUT-00 `BlindSignature`: the mint's signature on a blinded message.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BlindSignature {
    pub amount: u64,
    /// Keyset id.
    pub id: String,
    /// Blinded signature point `C_` (hex).
    #[serde(rename = "C_")]
    pub c: String,
    /// NUT-12 DLEQ proof that `C_` was signed with the keyset key. Absent in
    /// mock signing mode, where signatures are not real curve points.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub dleq: Option<DleqProof>,
}

/// NUT-12 `DLEQ` proof on a blind signature: `e` and `s` as 32-byte hex.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DleqProof {
    pub e: String,
    pub s: String,
}

/// NUT-07 `POST /v1/checkstate` request.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CheckStateRequest {
    /// `Y = hash_to_curve(secret)` of each proof to check (hex).
    #[serde(rename = "Ys")]
    pub ys: Vec<String>,
}

/// NUT-07 proof state.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "UPPERCASE")]
pub enum ProofStateKind {
    Unspent,
    Pending,
    Spent,
}

/// NUT-07 per-proof state entry.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ProofState {
    #[serde(rename = "Y")]
    pub y: String,
    pub state: ProofStateKind,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub witness: Option<String>,
}

/// NUT-07 `POST /v1/checkstate` response.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CheckStateResponse {
    pub states: Vec<ProofState>,
}

/// NUT-00 `Proof`: an unblinded token presented for melt/swap.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Proof {
    pub amount: u64,
    /// Keyset id.
    pub id: String,
    /// The secret message.
    pub secret: String,
    /// Unblinded signature point `C` (hex).
    #[serde(rename = "C")]
    pub c: String,
}

// ---------------------------------------------------------------------------
// NUT-04 mint (deposit)
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MintQuoteBolt11Request {
    pub amount: u64,
    pub unit: String,
    /// NUT-04 description (optional).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    /// NUT-20 locking pubkey (optional for bolt11): when set, minting
    /// requires a BIP-340 signature over the quote id and outputs.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pubkey: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "UPPERCASE")]
pub enum QuoteState {
    Unpaid,
    Paid,
    Issued,
    Pending,
}

/// Internal reservation state of a melt quote, persisted in the spent store
/// (see `docs/reserve-settle-receipts.md`). Distinct from the public
/// NUT-05 [`QuoteState`]: `Reserved` is reported as `Pending`, `Settled` as
/// `Paid`, and `Unpaid`/`Released` as `Unpaid`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MeltQuoteState {
    /// Quote created, no inputs reserved yet.
    Unpaid,
    /// Inputs marked pending; payout in flight or outcome unknown.
    Reserved,
    /// Payout confirmed; inputs burned.
    Settled,
    /// Payout never started or definitively failed; inputs unmarked.
    Released,
}

impl MeltQuoteState {
    pub fn as_str(&self) -> &'static str {
        match self {
            MeltQuoteState::Unpaid => "unpaid",
            MeltQuoteState::Reserved => "reserved",
            MeltQuoteState::Settled => "settled",
            MeltQuoteState::Released => "released",
        }
    }

    pub fn from_str(s: &str) -> Option<Self> {
        match s {
            "unpaid" => Some(MeltQuoteState::Unpaid),
            "reserved" => Some(MeltQuoteState::Reserved),
            "settled" => Some(MeltQuoteState::Settled),
            "released" => Some(MeltQuoteState::Released),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MintQuoteBolt11Response {
    pub quote: String,
    /// Payment request (bolt11 invoice; mocked in the scaffold).
    pub request: String,
    pub amount: u64,
    pub unit: String,
    pub state: QuoteState,
    /// Unix timestamp the quote expires.
    pub expiry: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MintBolt11Request {
    pub quote: String,
    pub outputs: Vec<BlindedMessage>,
    /// NUT-20 signature; required when the quote was created with a pubkey.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub signature: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MintBolt11Response {
    pub signatures: Vec<BlindSignature>,
}

// ---------------------------------------------------------------------------
// NUT-05 melt (withdrawal)
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MeltQuoteBolt11Request {
    /// bolt11 invoice (or, for Ark offboarding, an `ark:` address in future).
    pub request: String,
    pub unit: String,
    /// NUT-15 payment options (multi-path partial amount).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub options: Option<MeltQuoteOptions>,
}

/// NUT-15 `options` on a melt quote request.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct MeltQuoteOptions {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mpp: Option<MppOptions>,
}

/// NUT-15 partial multi-path payment: `amount` in millisatoshis.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MppOptions {
    pub amount: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MeltQuoteBolt11Response {
    pub quote: String,
    pub amount: u64,
    pub fee_reserve: u64,
    pub unit: String,
    pub state: QuoteState,
    pub expiry: u64,
    /// Payment preimage once the melt has settled (NUT-23).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub payment_preimage: Option<String>,
    /// NUT-08 change signatures once the melt has settled, served from the
    /// mint's persistence so a wallet that lost the POST melt response (or
    /// whose melt was settled by operator reconcile) can still recover its
    /// change. Same signatures, in the same output order, as the POST
    /// response carried.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub change: Option<Vec<BlindSignature>>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MeltBolt11Request {
    pub quote: String,
    pub inputs: Vec<Proof>,
    /// Mint quote UUIDs whose VTXO backing should be released on successful melt.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub token_ids: Option<Vec<String>>,
    /// NUT-08 blank outputs: blinded messages with undetermined amounts the
    /// mint imprints with the overpaid fee return. Wallets set `amount` to 0;
    /// the mint ignores it and assigns power-of-two amounts itself.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub outputs: Option<Vec<BlindedMessage>>,
}

/// NUT-02 keyset entry returned by `GET /v1/keysets`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct KeysetInfo {
    pub id: String,
    pub unit: String,
    pub active: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub input_fee_ppk: Option<u64>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct KeysetsResponse {
    pub keysets: Vec<KeysetInfo>,
}

/// NUT-01 keyset with its public keys, returned by `GET /v1/keys[/{id}]`.
///
/// `keys` maps amount -> compressed pubkey hex; serde renders u64 map keys
/// as JSON strings, matching the NUT-01 wire format.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct KeysetKeys {
    pub id: String,
    pub unit: String,
    pub keys: std::collections::BTreeMap<u64, String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct KeysResponse {
    pub keysets: Vec<KeysetKeys>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MeltBolt11Response {
    pub quote: String,
    pub state: QuoteState,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub payment_preimage: Option<String>,
    /// NUT-08: blind signatures for the overpaid fee return, in the same
    /// order as the blank outputs they were imprinted on. Only present when
    /// the wallet provided blank outputs and there is a positive return.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub change: Option<Vec<BlindSignature>>,
}

// ---------------------------------------------------------------------------
// Signed receipts (docs/reserve-settle-receipts.md)
// ---------------------------------------------------------------------------

/// A signed statement of what the mint did for one quote: issuance for a
/// mint, settlement or release for a melt. Receipts are chained
/// (`prev_hash`) and the hash is recorded in the PoL epoch log, so a receipt
/// can be checked against a published epoch root.
///
/// A receipt binds the quote id, amounts and outcome only. It does not
/// bind the input proofs or the change outputs, it proves a payment event
/// happened rather than who the caller was, and it is evidence of what the
/// mint says it did, not an independent solvency attestation.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MintReceipt {
    pub receipt_id: String,
    /// `mint` or `melt`.
    pub kind: String,
    pub quote_id: String,
    pub unit: String,
    /// Mint: issued amount. Melt: invoice amount paid out.
    pub amount_sat: u64,
    /// Melt: the fee the mint charged under its rule
    /// (`min(fee_reserve, measured fee)`, zero when the backend reports no
    /// measurement). Absent for mints.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub fee_charged_sat: Option<u64>,
    /// Melt: everything the mint kept above the invoice amount
    /// (`input_total - amount - change`): the charged fee plus any
    /// unreturned reserve (dust from too few blank outputs, or the full
    /// reserve when the wallet provided none). Absent for mints.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub retained_sat: Option<u64>,
    /// Melt: amount returned to the wallet as NUT-08 change.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub change_sat: Option<u64>,
    /// Mint: `issued`. Melt: `settled` or `released`.
    pub outcome: String,
    pub keyset_id: String,
    pub created_at: u64,
    /// Hash of the previous receipt in the mint's chain, `genesis` for the
    /// first.
    pub prev_hash: String,
    /// sha256 over the canonical receipt payload (see `receipts.rs`).
    pub receipt_hash: String,
    /// BIP-340 schnorr signature (hex) over `receipt_hash` by the mint's
    /// receipt key.
    pub signature: String,
    /// X-only (32-byte, BIP-340) public key (hex) of the mint's receipt
    /// signing key; also published in `GET /v1/info` as `receipt_pubkey`.
    pub pubkey: String,
}

/// `GET /v1/receipts/{quote_id}`
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ReceiptsResponse {
    pub receipts: Vec<MintReceipt>,
}

// ---------------------------------------------------------------------------
// NUT-03 swap
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SwapRequest {
    pub inputs: Vec<Proof>,
    pub outputs: Vec<BlindedMessage>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SwapResponse {
    pub signatures: Vec<BlindSignature>,
}

// ---------------------------------------------------------------------------
// NUT-06 info
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MintInfo {
    pub name: String,
    pub pubkey: String,
    pub version: String,
    pub description: String,
    pub contact: Vec<ContactInfo>,
    pub motd: Option<String>,
    pub nuts: serde_json::Value,
    /// X-only (32-byte, BIP-340) public key (hex) of the key that signs receipts.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub receipt_pubkey: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ContactInfo {
    pub method: String,
    pub info: String,
}

// ---------------------------------------------------------------------------
// Ark extension endpoints
// ---------------------------------------------------------------------------

/// `GET /ark/vtxo/{token_id}` — which VTXO backs a given token.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TokenVtxoResponse {
    pub token_id: String,
    pub vtxo: Vtxo,
    pub status: VtxoStatus,
}

/// `POST /ark/exit` — request a unilateral exit for a backing VTXO.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ExitRequest {
    pub token_id: String,
}

/// Result of a unilateral exit through the Ark wallet daemon.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ExitResult {
    /// First on-chain exit txid, or VTXO id while in progress.
    pub exit_txid: String,
    /// Exit phase: `started`, `processing`, `awaiting-delta`, `claimable`, `claimed`.
    pub phase: String,
    /// On-chain claim txid when `auto_claim` swept funds to `exit_claim_address`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub claim_txid: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ExitResponse {
    pub token_id: String,
    pub vtxo_id: String,
    /// Primary exit identifier (claim txid when available, else exit txid).
    pub txid: String,
    pub phase: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub claim_txid: Option<String>,
}

/// `GET /ark/refresh/status`
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RefreshStatusResponse {
    pub pending_refreshes: usize,
    pub next_expiry_height: Option<u64>,
    pub refresh_threshold_blocks: u64,
    pub current_block_height: u64,
}

// ---------------------------------------------------------------------------
// Transparency + PoL public responses
// ---------------------------------------------------------------------------

/// `GET /transparency/summary`
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TransparencySummary {
    pub mint_name: String,
    pub mint_url: String,
    pub version: String,
    pub git_commit: Option<String>,
    pub active_keysets: Vec<String>,
    pub vtxo_verify_mode: String,
    pub signatory_policy_enforced: bool,
    /// PoL cumulative outstanding ecash (sat).
    pub outstanding_ecash_sat: u64,
    /// Sum of active VTXO amounts (msat).
    pub active_vtxo_msat: u64,
    /// Sum mapped to outstanding tokens (msat).
    pub allocated_vtxo_msat: u64,
    /// Unallocated active reserve (msat).
    pub free_vtxo_msat: u64,
    pub pol_current_epoch: String,
    pub pol_last_closed_epoch: Option<String>,
    pub pol_last_closed_root: Option<String>,
    pub pol_last_ots_epoch: Option<String>,
    pub pol_last_ots_stamped_at: Option<u64>,
    pub ots_enabled: bool,
    pub refresh_pending: usize,
    pub next_vtxo_expiry_height: Option<u64>,
    pub solvency_ok: bool,
}

/// `GET /v1/pol/status`
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PolStatusResponse {
    pub active_keyset_id: String,
    pub current_epoch_day: String,
    pub open_mint_total_sat: u64,
    pub open_burn_total_sat: u64,
    pub outstanding_sat: u64,
    pub last_closed_epoch: Option<String>,
    pub last_closed_root: Option<String>,
    pub last_ots_stamped_epoch: Option<String>,
    pub last_ots_stamped_at: Option<u64>,
    pub ots_enabled: bool,
}

/// `GET /v1/pol/roots/{keyset_id}`
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PolRootsResponse {
    pub keyset_id: String,
    pub roots: Vec<PolEpochRootResponse>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PolEpochRootResponse {
    pub epoch_day: String,
    pub mint_total_sat: u64,
    pub burn_total_sat: u64,
    pub outstanding_sat: u64,
    pub root_hash: String,
    pub prev_hash: Option<String>,
    pub ots_stamped: bool,
    pub ots_calendar_url: Option<String>,
    pub ots_stamped_at: Option<u64>,
}

/// `GET /v1/pol/ots/{epoch_day}`
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PolOtsResponse {
    pub epoch_day: String,
    pub root_hash: String,
    pub proof_hex: String,
    pub calendar_url: String,
    pub stamped_at: u64,
}

// ---------------------------------------------------------------------------
// NUT-25 BOLT12 payment method
// ---------------------------------------------------------------------------

/// NUT-25 `POST /v1/mint/quote/bolt12` request. `amount` may be null for an
/// amountless offer; the NUT-20 locking `pubkey` is mandatory.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MintQuoteBolt12Request {
    pub amount: Option<u64>,
    pub unit: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    pub pubkey: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MintQuoteBolt12Response {
    pub quote: String,
    /// The bolt12 offer (mocked in the scaffold).
    pub request: String,
    pub amount: Option<u64>,
    pub unit: String,
    pub method: String,
    pub state: QuoteState,
    pub expiry: Option<u64>,
    pub pubkey: String,
    pub amount_paid: u64,
    pub amount_issued: u64,
    pub updated_at: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MintBolt12Request {
    pub quote: String,
    pub outputs: Vec<BlindedMessage>,
    /// NUT-20 signature; mandatory for bolt12 quotes.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub signature: Option<String>,
}

/// NUT-25 `POST /v1/melt/quote/bolt12` request: `request` is the bolt12
/// offer to pay; amountless offers carry the amount in `options`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MeltQuoteBolt12Request {
    pub request: String,
    pub unit: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub options: Option<AmountlessOptions>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AmountlessOptions {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub amountless: Option<AmountlessAmount>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AmountlessAmount {
    pub amount_msat: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MeltQuoteBolt12Response {
    pub quote: String,
    pub request: String,
    pub amount: u64,
    pub unit: String,
    pub method: String,
    pub fee_reserve: u64,
    pub state: QuoteState,
    pub expiry: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub payment_preimage: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub change: Option<Vec<BlindSignature>>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MeltBolt12Request {
    pub quote: String,
    pub inputs: Vec<Proof>,
    /// NUT-08 blank outputs for fee change (optional).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub outputs: Option<Vec<BlindedMessage>>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MeltBolt12Response {
    pub quote: String,
    pub request: String,
    pub amount: u64,
    pub unit: String,
    pub method: String,
    pub fee_reserve: u64,
    pub state: QuoteState,
    pub expiry: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub payment_preimage: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub change: Option<Vec<BlindSignature>>,
}

// ---------------------------------------------------------------------------
// NUT-17 WebSocket subscriptions
// ---------------------------------------------------------------------------

/// NUT-17 subscription kinds this mint accepts.
pub const WS_KINDS: [&str; 5] = [
    "bolt11_melt_quote",
    "bolt11_mint_quote",
    "bolt12_melt_quote",
    "bolt12_mint_quote",
    "proof_state",
];

/// NUT-17 JSON-RPC request from the wallet.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WsRequest {
    pub jsonrpc: String,
    pub method: String,
    #[serde(default)]
    pub params: serde_json::Value,
    pub id: i64,
}

/// NUT-17 `subscribe` params.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WsSubscribeParams {
    pub kind: String,
    #[serde(rename = "subId")]
    pub sub_id: String,
    pub filters: Vec<String>,
}

/// NUT-17 `unsubscribe` params.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WsUnsubscribeParams {
    #[serde(rename = "subId")]
    pub sub_id: String,
}
