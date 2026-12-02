//! End-to-end tests: full mint -> swap -> melt -> exit flows over HTTP via
//! the axum router, backed by the mock ASP and an in-memory SQLite inventory.

use std::sync::Arc;

use axum::body::Body;
use axum::http::{Request, StatusCode};
use http_body_util::BodyExt;
use serde_json::{json, Value};
use tower::ServiceExt;

use minerva_mint::api::router;
use minerva_mint::ark_client::MockArkClient;
use minerva_mint::blind_signer::build_blind_signer;
use minerva_mint::mint_backend::MintBackend;
use minerva_mint::pol::PolLedger;
use minerva_mint::receipts::{ReceiptSigner, ReceiptStore};
use minerva_mint::spent_store::SpentSecretStore;
use minerva_mint::vtxo_inventory::VtxoInventory;
use minerva_mint::AppConfig;
use minerva_mint::KEYSET_ID;

fn test_backend() -> Arc<MintBackend> {
    let config: AppConfig = toml::from_str(include_str!("../config.toml")).expect("config parses");
    backend_with_config(config)
}

fn backend_with_config(config: AppConfig) -> Arc<MintBackend> {
    let ark = Arc::new(MockArkClient::new(config.ark.default_vtxo_expiry));
    let signer = build_blind_signer(&config.signatory).expect("signer");
    Arc::new(MintBackend::new(
        config,
        ark,
        signer,
        VtxoInventory::open_in_memory().unwrap(),
        PolLedger::open_in_memory().unwrap(),
        SpentSecretStore::open_in_memory().unwrap(),
        ReceiptStore::open_in_memory().unwrap(),
        ReceiptSigner::dev(),
        None,
    ))
}

async fn request(
    app: &axum::Router,
    method: &str,
    uri: &str,
    body: Option<Value>,
) -> (StatusCode, Value) {
    let builder = Request::builder().method(method).uri(uri);
    let req = match body {
        Some(v) => builder
            .header("content-type", "application/json")
            .body(Body::from(v.to_string()))
            .unwrap(),
        None => builder.body(Body::empty()).unwrap(),
    };
    let res = app.clone().oneshot(req).await.unwrap();
    let status = res.status();
    let bytes = res.into_body().collect().await.unwrap().to_bytes();
    let value: Value = if bytes.is_empty() {
        Value::Null
    } else {
        serde_json::from_slice(&bytes).unwrap()
    };
    (status, value)
}

#[tokio::test]
async fn info_and_health() {
    let app = router(test_backend());

    let (status, body) = request(&app, "GET", "/v1/info", None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["name"], "Minerva Mint");
    assert_eq!(body["nuts"]["4"]["methods"][0]["method"], "bolt11");

    let (status, body) = request(&app, "GET", "/health", None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["status"], "ok");
    assert_eq!(body["ark_connected"], true);
    assert!(body["block_height"].as_u64().unwrap() > 0);
}

#[tokio::test]
async fn full_mint_swap_melt_flow_over_http() {
    let app = router(test_backend());

    // 1. Mint quote for 64 sat (mock ASP settles instantly -> PAID).
    let (status, quote) = request(
        &app,
        "POST",
        "/v1/mint/quote/bolt11",
        Some(json!({ "amount": 64, "unit": "sat" })),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(quote["state"], "PAID");
    let quote_id = quote["quote"].as_str().unwrap().to_string();

    let (status, polled) = request(
        &app,
        "GET",
        &format!("/v1/mint/quote/bolt11/{quote_id}"),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(polled["quote"], quote_id);
    assert_eq!(polled["state"], "PAID");

    // 2. Mint: one 64-sat blinded output (amounts must be powers of two).
    let outputs = json!([{ "amount": 64, "id": KEYSET_ID, "B_": "02blinded-a" }]);
    let (status, minted) = request(
        &app,
        "POST",
        "/v1/mint/bolt11",
        Some(json!({ "quote": quote_id, "outputs": outputs })),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let sigs = minted["signatures"].as_array().unwrap();
    assert_eq!(sigs.len(), 1);
    assert_eq!(sigs[0]["amount"], 64);

    // Re-minting the same quote must fail.
    let (status, _) = request(
        &app,
        "POST",
        "/v1/mint/bolt11",
        Some(json!({ "quote": quote_id, "outputs": outputs })),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);

    // 3. The issuance batch is mapped to a backing VTXO.
    let (status, mapped) = request(&app, "GET", &format!("/ark/vtxo/{quote_id}"), None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(mapped["status"], "active");
    assert!(mapped["vtxo"]["amount_msat"].as_u64().unwrap() >= 64_000);

    // 4. Swap the 64-sat proof into two 32-sat tokens.
    let proof = json!({
        "amount": 64, "id": KEYSET_ID,
        "secret": "secret-a", "C": sigs[0]["C_"],
    });
    let swap_outputs = json!([
        { "amount": 32, "id": KEYSET_ID, "B_": "02blinded-b" },
        { "amount": 32, "id": KEYSET_ID, "B_": "02blinded-c" },
    ]);
    let (status, swapped) = request(
        &app,
        "POST",
        "/v1/swap",
        Some(json!({ "inputs": [proof], "outputs": swap_outputs })),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(swapped["signatures"].as_array().unwrap().len(), 2);

    // Replaying the spent proof must fail.
    let (status, body) = request(
        &app,
        "POST",
        "/v1/swap",
        Some(json!({ "inputs": [proof], "outputs": swap_outputs })),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert!(body["detail"].as_str().unwrap().contains("spent"));

    // 5. Melt. The scaffold derives the amount from the request string:
    //    "lnbc1" -> 5 chars * 100 = 500 sat, fee reserve 5 sat.
    let (status, melt_quote) = request(
        &app,
        "POST",
        "/v1/melt/quote/bolt11",
        Some(json!({ "request": "lnbc1", "unit": "sat" })),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(melt_quote["state"], "UNPAID");
    assert_eq!(melt_quote["amount"], 500);
    assert_eq!(melt_quote["fee_reserve"], 5);
    let melt_quote_id = melt_quote["quote"].as_str().unwrap().to_string();

    // Mint a 512-sat token to cover 500 + 5.
    let (_, q2) = request(
        &app,
        "POST",
        "/v1/mint/quote/bolt11",
        Some(json!({ "amount": 512, "unit": "sat" })),
    )
    .await;
    let q2_id = q2["quote"].as_str().unwrap().to_string();
    let (status, minted2) = request(
        &app,
        "POST",
        "/v1/mint/bolt11",
        Some(json!({
            "quote": q2_id,
            "outputs": [{ "amount": 512, "id": KEYSET_ID, "B_": "02blinded-d" }],
        })),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let sig512 = &minted2["signatures"][0];

    let (status, melted) = request(
        &app,
        "POST",
        "/v1/melt/bolt11",
        Some(json!({
            "quote": melt_quote_id,
            "inputs": [{
                "amount": 512, "id": KEYSET_ID,
                "secret": "secret-512", "C": sig512["C_"],
            }],
        })),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(melted["state"], "PAID");
    assert_eq!(melted["payment_preimage"].as_str().unwrap().len(), 64);

    // 6. Refresh status endpoint responds with scheduler info.
    let (status, refresh) = request(&app, "GET", "/ark/refresh/status", None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(refresh["refresh_threshold_blocks"], 144);
    assert!(refresh["current_block_height"].as_u64().unwrap() > 0);
    assert!(refresh.get("pending_refreshes").is_some());

    // 7. Transparency summary reflects issuance + backing (64 sat left after melt).
    let (status, summary) = request(&app, "GET", "/transparency/summary", None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(summary["outstanding_ecash_sat"], 64);
    assert!(summary["active_vtxo_msat"].as_u64().unwrap() > 0);
    assert_eq!(summary["solvency_ok"], true);
    assert_eq!(summary["signatory_policy_enforced"], true);

    let (status, pol) = request(&app, "GET", "/v1/pol/status", None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(pol["outstanding_sat"].as_u64().unwrap(), 64);
}

#[tokio::test]
async fn unilateral_exit_over_http() {
    let app = router(test_backend());

    let (_, quote) = request(
        &app,
        "POST",
        "/v1/mint/quote/bolt11",
        Some(json!({ "amount": 32, "unit": "sat" })),
    )
    .await;
    let quote_id = quote["quote"].as_str().unwrap().to_string();
    let (status, _) = request(
        &app,
        "POST",
        "/v1/mint/bolt11",
        Some(json!({
            "quote": quote_id,
            "outputs": [{ "amount": 32, "id": KEYSET_ID, "B_": "02blinded-x" }],
        })),
    )
    .await;
    assert_eq!(status, StatusCode::OK);

    let (status, exit) = request(
        &app,
        "POST",
        "/ark/exit",
        Some(json!({ "token_id": quote_id })),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(exit["token_id"], quote_id.as_str());
    assert_eq!(exit["txid"].as_str().unwrap().len(), 64);

    // Mapping is released after the exit.
    let (status, _) = request(&app, "GET", &format!("/ark/vtxo/{quote_id}"), None).await;
    assert_eq!(status, StatusCode::NOT_FOUND);

    // A second exit for the same token fails.
    let (status, _) = request(
        &app,
        "POST",
        "/ark/exit",
        Some(json!({ "token_id": quote_id })),
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn invalid_requests_are_rejected() {
    let app = router(test_backend());

    // Unsupported unit.
    let (status, _) = request(
        &app,
        "POST",
        "/v1/mint/quote/bolt11",
        Some(json!({ "amount": 4, "unit": "usd" })),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);

    // Non-power-of-two output amount.
    let (_, quote) = request(
        &app,
        "POST",
        "/v1/mint/quote/bolt11",
        Some(json!({ "amount": 3, "unit": "sat" })),
    )
    .await;
    let (status, body) = request(
        &app,
        "POST",
        "/v1/mint/bolt11",
        Some(json!({
            "quote": quote["quote"],
            "outputs": [{ "amount": 3, "id": KEYSET_ID, "B_": "02blinded-z" }],
        })),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert!(body["detail"].as_str().unwrap().contains("power of two"));

    // Unknown mint quote.
    let (status, _) = request(
        &app,
        "POST",
        "/v1/mint/bolt11",
        Some(json!({
            "quote": "nonexistent",
            "outputs": [{ "amount": 2, "id": KEYSET_ID, "B_": "02blinded-w" }],
        })),
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn melt_releases_vtxo_backing_with_token_ids() {
    let mut config: AppConfig =
        toml::from_str(include_str!("../config.toml")).expect("config parses");
    config.trust.release_backing_on_melt = true;

    let ark = Arc::new(MockArkClient::new(config.ark.default_vtxo_expiry));
    let signer = build_blind_signer(&config.signatory).expect("signer");
    let backend = Arc::new(MintBackend::new(
        config,
        ark,
        signer,
        VtxoInventory::open_in_memory().unwrap(),
        PolLedger::open_in_memory().unwrap(),
        SpentSecretStore::open_in_memory().unwrap(),
        ReceiptStore::open_in_memory().unwrap(),
        ReceiptSigner::dev(),
        None,
    ));
    let app = router(backend);

    let (_, quote_a) = request(
        &app,
        "POST",
        "/v1/mint/quote/bolt11",
        Some(json!({ "amount": 64, "unit": "sat" })),
    )
    .await;
    let quote_a_id = quote_a["quote"].as_str().unwrap().to_string();
    let (status, _) = request(
        &app,
        "POST",
        "/v1/mint/bolt11",
        Some(json!({
            "quote": quote_a_id,
            "outputs": [{ "amount": 64, "id": KEYSET_ID, "B_": "02blinded-keep" }],
        })),
    )
    .await;
    assert_eq!(status, StatusCode::OK);

    let (_, quote_b) = request(
        &app,
        "POST",
        "/v1/mint/quote/bolt11",
        Some(json!({ "amount": 512, "unit": "sat" })),
    )
    .await;
    let quote_b_id = quote_b["quote"].as_str().unwrap().to_string();
    let (status, minted_b) = request(
        &app,
        "POST",
        "/v1/mint/bolt11",
        Some(json!({
            "quote": quote_b_id,
            "outputs": [{ "amount": 512, "id": KEYSET_ID, "B_": "02blinded-melt" }],
        })),
    )
    .await;
    assert_eq!(status, StatusCode::OK);

    let (_, melt_quote) = request(
        &app,
        "POST",
        "/v1/melt/quote/bolt11",
        Some(json!({ "request": "lnbc1", "unit": "sat" })),
    )
    .await;
    let melt_quote_id = melt_quote["quote"].as_str().unwrap().to_string();
    let sig = &minted_b["signatures"][0];

    let (status, melted) = request(
        &app,
        "POST",
        "/v1/melt/bolt11",
        Some(json!({
            "quote": melt_quote_id,
            "inputs": [{
                "amount": 512, "id": KEYSET_ID,
                "secret": "secret-melt", "C": sig["C_"],
            }],
            "token_ids": [quote_b_id.clone()],
        })),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(melted["state"], "PAID");

    let (status, _) = request(&app, "GET", &format!("/ark/vtxo/{quote_b_id}"), None).await;
    assert_eq!(status, StatusCode::NOT_FOUND);

    let (status, kept) = request(&app, "GET", &format!("/ark/vtxo/{quote_a_id}"), None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(kept["status"], "active");
}

#[tokio::test]
async fn melt_returns_nut08_change_and_signed_receipt_over_http() {
    let app = router(test_backend());

    // Mint 1024 sat of proofs.
    let (_, quote) = request(
        &app,
        "POST",
        "/v1/mint/quote/bolt11",
        Some(json!({ "amount": 1024, "unit": "sat" })),
    )
    .await;
    let mint_quote_id = quote["quote"].as_str().unwrap().to_string();
    let (status, minted) = request(
        &app,
        "POST",
        "/v1/mint/bolt11",
        Some(json!({
            "quote": mint_quote_id,
            "outputs": [{ "amount": 1024, "id": KEYSET_ID, "B_": "02blinded-change" }],
        })),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let sig = &minted["signatures"][0];

    // Melt quote: mock mode "lnbc1" is a 500 sat invoice with a 5 sat reserve.
    let (_, melt_quote) = request(
        &app,
        "POST",
        "/v1/melt/quote/bolt11",
        Some(json!({ "request": "lnbc1", "unit": "sat" })),
    )
    .await;
    let melt_quote_id = melt_quote["quote"].as_str().unwrap().to_string();

    // Melt with NUT-08 blank outputs; mock payout measures a zero fee, so
    // 1024 - 500 = 524 comes back as change (4 + 8 + 512, ascending).
    let (status, melted) = request(
        &app,
        "POST",
        "/v1/melt/bolt11",
        Some(json!({
            "quote": melt_quote_id,
            "inputs": [{
                "amount": 1024, "id": KEYSET_ID,
                "secret": "secret-change", "C": sig["C_"],
            }],
            "outputs": [
                { "amount": 0, "id": KEYSET_ID, "B_": "02blank-1" },
                { "amount": 0, "id": KEYSET_ID, "B_": "02blank-2" },
                { "amount": 0, "id": KEYSET_ID, "B_": "02blank-3" },
            ],
        })),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(melted["state"], "PAID");
    let change = melted["change"].as_array().unwrap();
    let amounts: Vec<u64> = change
        .iter()
        .map(|c| c["amount"].as_u64().unwrap())
        .collect();
    assert_eq!(amounts, vec![4, 8, 512]);

    // The mint's info publishes NUT-08 support and the receipt pubkey.
    let (_, info) = request(&app, "GET", "/v1/info", None).await;
    assert_eq!(info["nuts"]["8"]["supported"], true);
    assert_eq!(info["receipt_pubkey"].as_str().unwrap().len(), 64);

    // The settled melt has a signed receipt; the mint quote has its own.
    let (status, receipts) =
        request(&app, "GET", &format!("/v1/receipts/{melt_quote_id}"), None).await;
    assert_eq!(status, StatusCode::OK);
    let receipts = receipts["receipts"].as_array().unwrap();
    assert_eq!(receipts.len(), 1);
    assert_eq!(receipts[0]["kind"], "melt");
    assert_eq!(receipts[0]["outcome"], "settled");
    assert_eq!(receipts[0]["amount_sat"], 500);
    assert_eq!(receipts[0]["fee_charged_sat"], 0);
    assert_eq!(receipts[0]["change_sat"], 524);
    assert_eq!(receipts[0]["receipt_hash"].as_str().unwrap().len(), 64);

    let (_, mint_receipts) =
        request(&app, "GET", &format!("/v1/receipts/{mint_quote_id}"), None).await;
    let mint_receipts = mint_receipts["receipts"].as_array().unwrap();
    assert_eq!(mint_receipts.len(), 1);
    assert_eq!(mint_receipts[0]["outcome"], "issued");
    // The melt receipt chains onto the mint receipt.
    assert_eq!(receipts[0]["prev_hash"], mint_receipts[0]["receipt_hash"]);
}

fn y_hex(secret: &str) -> String {
    cdk_common::dhke::hash_to_curve(secret.as_bytes())
        .unwrap()
        .to_string()
}

#[tokio::test]
async fn nut07_checkstate_reports_unspent_then_spent() {
    let app = router(test_backend());

    let (_, body) = request(&app, "GET", "/v1/info", None).await;
    assert_eq!(body["nuts"]["7"]["supported"], true);
    // The mock signatory does not produce DLEQ proofs, so NUT-12 is not advertised.
    assert_eq!(body["nuts"]["12"]["supported"], false);

    let (_, quote) = request(
        &app,
        "POST",
        "/v1/mint/quote/bolt11",
        Some(json!({ "amount": 64, "unit": "sat" })),
    )
    .await;
    let quote_id = quote["quote"].as_str().unwrap().to_string();
    let (_, minted) = request(
        &app,
        "POST",
        "/v1/mint/bolt11",
        Some(json!({
            "quote": quote_id,
            "outputs": [{ "amount": 64, "id": KEYSET_ID, "B_": "02blinded-y" }],
        })),
    )
    .await;
    let c = minted["signatures"][0]["C_"].clone();
    assert!(minted["signatures"][0].get("dleq").is_none());

    let y = y_hex("secret-y");
    let (status, before) =
        request(&app, "POST", "/v1/checkstate", Some(json!({ "Ys": [y] }))).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(before["states"][0]["Y"], y);
    assert_eq!(before["states"][0]["state"], "UNSPENT");

    let (status, _) = request(
        &app,
        "POST",
        "/v1/swap",
        Some(json!({
            "inputs": [{ "amount": 64, "id": KEYSET_ID, "secret": "secret-y", "C": c }],
            "outputs": [{ "amount": 64, "id": KEYSET_ID, "B_": "02blinded-z" }],
        })),
    )
    .await;
    assert_eq!(status, StatusCode::OK);

    let other = y_hex("never-seen");
    let (_, after) = request(
        &app,
        "POST",
        "/v1/checkstate",
        Some(json!({ "Ys": [y.to_uppercase(), other] })),
    )
    .await;
    assert_eq!(after["states"][0]["state"], "SPENT");
    assert_eq!(after["states"][1]["state"], "UNSPENT");

    let (status, _) = request(
        &app,
        "POST",
        "/v1/checkstate",
        Some(json!({ "Ys": ["not-a-point"] })),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
}

// ---------------------------------------------------------------------------
// NUT-15 / NUT-20 / NUT-21 / NUT-25 end-to-end coverage
// ---------------------------------------------------------------------------

use k256::schnorr::signature::Signer as _;
use minerva_mint::mint_backend::mint_quote_sig_message;
use minerva_mint::types::BlindedMessage;
use sha2::{Digest, Sha256};

/// A hex B_ that decodes as a 33-byte compressed point (NUT-20 hex-decodes
/// B_ when building the message to sign).
const VALID_B_HEX: &str = "021111111111111111111111111111111111111111111111111111111111111111";

fn nut20_lock() -> (k256::schnorr::SigningKey, String) {
    let sk = k256::schnorr::SigningKey::random(&mut rand::rngs::OsRng);
    let x = sk.verifying_key().to_bytes();
    let mut compressed = vec![0x02u8];
    compressed.extend_from_slice(&x);
    (sk, hex::encode(compressed))
}

fn nut20_signature(
    sk: &k256::schnorr::SigningKey,
    quote_id: &str,
    outputs: &[BlindedMessage],
) -> String {
    let msg = mint_quote_sig_message(quote_id, outputs).unwrap();
    let digest = Sha256::digest(&msg);
    let sig: k256::schnorr::Signature = sk.sign(digest.as_slice());
    hex::encode(sig.to_bytes())
}

#[tokio::test]
async fn bolt12_mint_flow_with_nut20_signature() {
    let app = router(test_backend());
    let (sk, pubkey) = nut20_lock();

    // 1. BOLT12 mint quote: PAID on the mock ASP, carries the lock and the
    //    NUT-25 payment accounting fields.
    let (status, quote) = request(
        &app,
        "POST",
        "/v1/mint/quote/bolt12",
        Some(json!({ "amount": 64, "unit": "sat", "pubkey": pubkey })),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(quote["method"], "bolt12");
    assert_eq!(quote["state"], "PAID");
    assert_eq!(quote["pubkey"], pubkey);
    assert_eq!(quote["amount_paid"], 64);
    assert_eq!(quote["amount_issued"], 0);
    let quote_id = quote["quote"].as_str().unwrap().to_string();

    let outputs = vec![BlindedMessage {
        amount: 64,
        id: KEYSET_ID.to_string(),
        b: VALID_B_HEX.to_string(),
    }];
    let outputs_json = json!([{ "amount": 64, "id": KEYSET_ID, "B_": VALID_B_HEX }]);

    // 2. NUT-20 signature is mandatory for bolt12 quotes.
    let (status, body) = request(
        &app,
        "POST",
        "/v1/mint/bolt12",
        Some(json!({ "quote": quote_id, "outputs": outputs_json })),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(body["code"], 20008);

    // 3. A signature over a different quote id is rejected.
    let bad_sig = nut20_signature(&sk, "some-other-quote", &outputs);
    let (status, body) = request(
        &app,
        "POST",
        "/v1/mint/bolt12",
        Some(json!({ "quote": quote_id, "outputs": outputs_json, "signature": bad_sig })),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(body["code"], 20008);

    // 4. The correct BIP-340 signature unlocks the mint.
    let sig = nut20_signature(&sk, &quote_id, &outputs);
    let (status, minted) = request(
        &app,
        "POST",
        "/v1/mint/bolt12",
        Some(json!({ "quote": quote_id, "outputs": outputs_json, "signature": sig })),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(minted["signatures"].as_array().unwrap().len(), 1);

    // 5. Issuance accounting is visible on the quote.
    let (status, polled) = request(
        &app,
        "GET",
        &format!("/v1/mint/quote/bolt12/{quote_id}"),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(polled["amount_issued"], 64);
    assert_eq!(polled["state"], "ISSUED");
}

#[tokio::test]
async fn bolt12_melt_flow_with_amountless_amount() {
    let app = router(test_backend());

    // Mock bolt12 offers are amountless: the amount comes from options.
    let (status, quote) = request(
        &app,
        "POST",
        "/v1/melt/quote/bolt12",
        Some(json!({
            "request": "lno1mockoffer",
            "unit": "sat",
            "options": { "amountless": { "amount_msat": 250_000 } },
        })),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(quote["method"], "bolt12");
    assert_eq!(quote["amount"], 250);
    assert_eq!(quote["state"], "UNPAID");
    let quote_id = quote["quote"].as_str().unwrap().to_string();
    let total_needed = quote["amount"].as_u64().unwrap() + quote["fee_reserve"].as_u64().unwrap();

    // Without options.amountless.amount_msat the quote is refused.
    let (status, _) = request(
        &app,
        "POST",
        "/v1/melt/quote/bolt12",
        Some(json!({ "request": "lno1mockoffer", "unit": "sat" })),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);

    // Mint enough to cover amount + fee reserve, then melt.
    let mint_amount = total_needed.next_power_of_two();
    let (_, mq) = request(
        &app,
        "POST",
        "/v1/mint/quote/bolt11",
        Some(json!({ "amount": mint_amount, "unit": "sat" })),
    )
    .await;
    let mq_id = mq["quote"].as_str().unwrap().to_string();
    let (status, minted) = request(
        &app,
        "POST",
        "/v1/mint/bolt11",
        Some(json!({
            "quote": mq_id,
            "outputs": [{ "amount": mint_amount, "id": KEYSET_ID, "B_": "02blinded-mpp" }],
        })),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let proof = json!({
        "amount": mint_amount, "id": KEYSET_ID,
        "secret": "secret-bolt12-melt", "C": minted["signatures"][0]["C_"],
    });
    let (status, melt) = request(
        &app,
        "POST",
        "/v1/melt/bolt12",
        Some(json!({ "quote": quote_id, "inputs": [proof] })),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(melt["state"], "PAID");
}

#[tokio::test]
async fn nut15_mpp_partial_melt_quote() {
    let app = router(test_backend());

    // The mock decodes "lnbc1" to a 500 sat invoice; pay only half as one
    // leg of a multi-path payment (amount in msat).
    let (status, quote) = request(
        &app,
        "POST",
        "/v1/melt/quote/bolt11",
        Some(json!({
            "request": "lnbc1",
            "unit": "sat",
            "options": { "mpp": { "amount": 250_000 } },
        })),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(quote["amount"], 250);
    assert_eq!(quote["state"], "UNPAID");
    let quote_id = quote["quote"].as_str().unwrap().to_string();

    // An mpp amount above the invoice amount is refused.
    let (status, _) = request(
        &app,
        "POST",
        "/v1/melt/quote/bolt11",
        Some(json!({
            "request": "lnbc1",
            "unit": "sat",
            "options": { "mpp": { "amount": 600_000 } },
        })),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);

    // Melt the partial amount: mint 256 sat to cover 250 + fee reserve.
    let (_, mq) = request(
        &app,
        "POST",
        "/v1/mint/quote/bolt11",
        Some(json!({ "amount": 256, "unit": "sat" })),
    )
    .await;
    let mq_id = mq["quote"].as_str().unwrap().to_string();
    let (status, minted) = request(
        &app,
        "POST",
        "/v1/mint/bolt11",
        Some(json!({
            "quote": mq_id,
            "outputs": [{ "amount": 256, "id": KEYSET_ID, "B_": "02blinded-nut15" }],
        })),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let proof = json!({
        "amount": 256, "id": KEYSET_ID,
        "secret": "secret-nut15", "C": minted["signatures"][0]["C_"],
    });
    let (status, melt) = request(
        &app,
        "POST",
        "/v1/melt/bolt11",
        Some(json!({ "quote": quote_id, "inputs": [proof] })),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(melt["state"], "PAID");
    assert!(melt["payment_preimage"].as_str().is_some());
}

fn b64url(data: &[u8]) -> String {
    const ALPHABET: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_";
    let mut out = String::new();
    for chunk in data.chunks(3) {
        let b = [
            chunk[0],
            *chunk.get(1).unwrap_or(&0),
            *chunk.get(2).unwrap_or(&0),
        ];
        let n = ((b[0] as u32) << 16) | ((b[1] as u32) << 8) | b[2] as u32;
        out.push(ALPHABET[(n >> 18) as usize & 63] as char);
        out.push(ALPHABET[(n >> 12) as usize & 63] as char);
        if chunk.len() > 1 {
            out.push(ALPHABET[(n >> 6) as usize & 63] as char);
        }
        if chunk.len() > 2 {
            out.push(ALPHABET[n as usize & 63] as char);
        }
    }
    out
}

async fn request_with_cat(
    app: &axum::Router,
    method: &str,
    uri: &str,
    body: Option<Value>,
    cat: Option<&str>,
) -> (StatusCode, Value) {
    let builder = Request::builder().method(method).uri(uri);
    let builder = match cat {
        Some(t) => builder.header("clear-auth", t),
        None => builder,
    };
    let req = match body {
        Some(v) => builder
            .header("content-type", "application/json")
            .body(Body::from(v.to_string()))
            .unwrap(),
        None => builder.body(Body::empty()).unwrap(),
    };
    let res = app.clone().oneshot(req).await.unwrap();
    let status = res.status();
    let bytes = res.into_body().collect().await.unwrap().to_bytes();
    let value: Value = if bytes.is_empty() {
        Value::Null
    } else {
        serde_json::from_slice(&bytes).unwrap()
    };
    (status, value)
}

#[tokio::test]
async fn nut21_clear_auth_guards_protected_endpoints() {
    use minerva_mint::config::{AuthConfig, ProtectedEndpoint};

    // Static ES256 keypair; the mint verifies against the inline JWKS.
    let sk = p256::ecdsa::SigningKey::random(&mut rand::rngs::OsRng);
    let point = sk.verifying_key().to_encoded_point(false);
    let jwks = json!({
        "keys": [{
            "kty": "EC", "crv": "P-256", "kid": "test-key",
            "x": b64url(point.x().unwrap()),
            "y": b64url(point.y().unwrap()),
        }]
    });

    let mut config: AppConfig =
        toml::from_str(include_str!("../config.toml")).expect("config parses");
    config.auth = AuthConfig {
        enabled: true,
        openid_discovery: None,
        client_id: None,
        issuer: Some("https://issuer.example".into()),
        jwks_json: Some(jwks.to_string()),
        protected_endpoints: vec![ProtectedEndpoint {
            method: "POST".into(),
            path: "/v1/mint/quote/*".into(),
        }],
    };
    let app = router(backend_with_config(config));

    let mint_quote = || json!({ "amount": 8, "unit": "sat" });

    // No header -> 401 with NUT-21 code 30001.
    let (status, body) = request_with_cat(
        &app,
        "POST",
        "/v1/mint/quote/bolt11",
        Some(mint_quote()),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    assert_eq!(body["code"], 30001);

    // A malformed CAT -> 401 with code 30002.
    let (status, body) = request_with_cat(
        &app,
        "POST",
        "/v1/mint/quote/bolt11",
        Some(mint_quote()),
        Some("not-a-jwt"),
    )
    .await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    assert_eq!(body["code"], 30002);

    // A valid CAT passes.
    let exp = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs()
        + 600;
    let header = b64url(br#"{"alg":"ES256","typ":"JWT","kid":"test-key"}"#);
    let claims = b64url(
        json!({"iss": "https://issuer.example", "sub": "wallet-1", "exp": exp})
            .to_string()
            .as_bytes(),
    );
    let input = format!("{header}.{claims}");
    use p256::ecdsa::signature::Signer as _;
    let sig: p256::ecdsa::Signature = sk.sign(input.as_bytes());
    let cat = format!("{input}.{}", b64url(&sig.to_bytes()));

    let (status, quote) = request_with_cat(
        &app,
        "POST",
        "/v1/mint/quote/bolt11",
        Some(mint_quote()),
        Some(&cat),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert!(quote["quote"].as_str().is_some());

    // Endpoints outside the protected list stay open.
    let (status, _) = request_with_cat(&app, "GET", "/v1/info", None, None).await;
    assert_eq!(status, StatusCode::OK);
    let (status, _) = request_with_cat(
        &app,
        "POST",
        "/v1/melt/quote/bolt11",
        Some(json!({ "request": "lnbc1", "unit": "sat" })),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
}
