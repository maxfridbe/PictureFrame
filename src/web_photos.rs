// Rust guideline compliant 2026-02-21

//! IndexedDB-backed photo persistence for the web target (wasm32 only).
//!
//! Database `"pictureframe"`, object store `"photos"`: keys are file-name
//! strings, values are the raw image bytes (`Uint8Array`). The in-memory
//! mirror is `crate::photos::WEB_STORE`; this module only handles durability
//! across page reloads. IndexedDB is asynchronous, so every operation is an
//! `async fn` built on `JsFuture` + request `onsuccess`/`onerror` closures.

use wasm_bindgen::JsCast;
use wasm_bindgen::prelude::*;
use wasm_bindgen_futures::JsFuture;

const DB_NAME: &str = "pictureframe";
const STORE_NAME: &str = "photos";
const DB_VERSION: u32 = 1;

/// Wraps an IDB request in a promise resolved with its `result()` value.
fn req_promise(req: &web_sys::IdbRequest) -> js_sys::Promise {
    let req = req.clone();
    js_sys::Promise::new(&mut move |resolve, reject| {
        let success_req = req.clone();
        let success = Closure::wrap(Box::new(move |_ev: JsValue| {
            let result = success_req.result().unwrap_or(JsValue::NULL);
            let _ = resolve.call1(&JsValue::NULL, &result);
        }) as Box<dyn FnMut(JsValue)>);
        req.set_onsuccess(Some(success.as_ref().unchecked_ref()));
        // Keep the closure alive: JS fires it after this function returns.
        success.forget();

        let error_req = req.clone();
        let error = Closure::wrap(Box::new(move |_ev: JsValue| {
            let msg = error_req
                .error()
                .ok()
                .flatten()
                .map(|e| e.message())
                .unwrap_or_else(|| "IndexedDB request failed".to_owned());
            let _ = reject.call1(&JsValue::NULL, &JsValue::from_str(&msg));
        }) as Box<dyn FnMut(JsValue)>);
        req.set_onerror(Some(error.as_ref().unchecked_ref()));
        error.forget();
    })
}

/// Opens the database (creating the object store on first run).
async fn open_db() -> Result<web_sys::IdbDatabase, JsValue> {
    let Some(window) = web_sys::window() else {
        return Err(JsValue::from_str("no window"));
    };
    let factory = window
        .indexed_db()?
        .ok_or_else(|| JsValue::from_str("IndexedDB unavailable"))?;
    let open_req = factory.open_with_u32(DB_NAME, DB_VERSION)?;
    // Clone for the upgrade handler: during `upgradeneeded` the request's
    // result() is the database, and the object store may be created there.
    let upgrade_req = open_req.clone();
    let upgrade = Closure::wrap(Box::new(move |_ev: JsValue| {
        let Ok(db) = upgrade_req.result().and_then(|v| v.dyn_into::<web_sys::IdbDatabase>()) else {
            return;
        };
        let _ = db.create_object_store(STORE_NAME);
    }) as Box<dyn FnMut(JsValue)>);
    open_req.set_onupgradeneeded(Some(upgrade.as_ref().unchecked_ref()));
    // Keep the closure alive until the version-change event fires.
    upgrade.forget();

    let open_js: JsValue = open_req.into();
    let promise = js_sys::Promise::new(&mut move |resolve, reject| {
        let open_for_success = open_js.clone();
        let reject_for_success = reject.clone();
        let success = Closure::wrap(Box::new(move |_ev: JsValue| {
            // `result()` of a completed open request is the IDBDatabase.
            let db = open_for_success
                .dyn_ref::<web_sys::IdbOpenDbRequest>()
                .and_then(|r| r.result().ok());
            match db {
                Some(db) => {
                    let _ = resolve.call1(&JsValue::NULL, &db);
                }
                None => {
                    let _ = reject_for_success
                        .call1(&JsValue::NULL, &JsValue::from_str("open result not a database"));
                }
            }
        }) as Box<dyn FnMut(JsValue)>);
        let _ = js_sys::Reflect::set(
            &open_js,
            &JsValue::from_str("onsuccess"),
            success.as_ref().unchecked_ref(),
        );
        success.forget();

        let error = Closure::wrap(Box::new(move |_ev: JsValue| {
            let _ = reject.call1(&JsValue::NULL, &JsValue::from_str("IndexedDB open failed"));
        }) as Box<dyn FnMut(JsValue)>);
        let _ = js_sys::Reflect::set(
            &open_js,
            &JsValue::from_str("onerror"),
            error.as_ref().unchecked_ref(),
        );
        error.forget();
    });
    let db_js = JsFuture::from(promise).await?;
    db_js.dyn_into::<web_sys::IdbDatabase>()
}

/// Readwrite transaction on the photos store.
async fn store_rw() -> Result<web_sys::IdbObjectStore, JsValue> {
    let db = open_db().await?;
    let tx = db.transaction_with_str_and_mode(STORE_NAME, web_sys::IdbTransactionMode::Readwrite)?;
    tx.object_store(STORE_NAME)
}

/// Persists one photo record.
pub async fn put(name: &str, bytes: &[u8]) -> Result<(), JsValue> {
    let store = store_rw().await?;
    let data = js_sys::Uint8Array::from(bytes);
    let req = store.put_with_key(&data, &JsValue::from_str(name))?;
    JsFuture::from(req_promise(&req)).await?;
    Ok(())
}

/// Deletes one photo record.
pub async fn delete(name: &str) -> Result<(), JsValue> {
    let store = store_rw().await?;
    let req = store.delete(&JsValue::from_str(name))?;
    JsFuture::from(req_promise(&req)).await?;
    Ok(())
}

/// Reads every stored photo (name, bytes). Empty list when the store is empty.
pub async fn load_all() -> Result<Vec<(String, Vec<u8>)>, JsValue> {
    let db = open_db().await?;
    let tx = db.transaction_with_str_and_mode(STORE_NAME, web_sys::IdbTransactionMode::Readonly)?;
    let store = tx.object_store(STORE_NAME)?;
    let keys_req = store.get_all_keys()?;
    let keys: js_sys::Array = JsFuture::from(req_promise(&keys_req)).await?.dyn_into()?;
    let mut out = Vec::new();
    for i in 0..keys.length() {
        let Some(key) = keys.get(i).as_string() else {
            continue;
        };
        let get_req = store.get(&JsValue::from_str(&key))?;
        let val = JsFuture::from(req_promise(&get_req)).await?;
        let arr = js_sys::Uint8Array::new(&val);
        out.push((key, arr.to_vec()));
    }
    Ok(out)
}

/// Pending test-slide override (wasm32 only): slide duration in DECISECONDS,
/// 0 = no override. Set by the `?pf_test=...&slide_secs=N` hook BEFORE
/// `start()`; applied by `FrameConfig::load` on wasm so the override survives
/// the config load and is never saved back to localStorage. Transition is
/// forced to 1.0 s while the override is active.
#[cfg(target_arch = "wasm32")]
pub static PENDING_SLIDE_OVERRIDE: std::sync::atomic::AtomicI32 = std::sync::atomic::AtomicI32::new(0);

/// Test hook (wasm32 only): `?pf_test=...&play_radio` asks the first `tick()`
/// to start the radio (browser autoplay must be allowed). Consumed once.
#[cfg(target_arch = "wasm32")]
pub static PENDING_PLAY_RADIO: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// Test hook (wasm32 only): `?pf_test=settings` (or `&settings`) opens the
/// Settings screen on the first frame without a hold gesture.
#[cfg(target_arch = "wasm32")]
pub static PENDING_OPEN_SETTINGS: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// Test hook (wasm32 only): `&click=X;Y` (CSS pixels relative to the canvas)
/// synthesizes one Down+Up pointer sequence on the first tick through the
/// SAME scaling pipeline as the real mouse handlers, proving hit-testing is
/// aligned at scaled sizes. Consumed once.
#[cfg(target_arch = "wasm32")]
#[derive(Clone, Copy)]
pub enum ClickTarget {
    /// CSS pixels relative to the canvas.
    Css(f32, f32),
    /// The timer "+1m" button (rect captured while drawing; design points).
    TimerPlus1m,
}

/// Test hook: pending click target.
#[cfg(target_arch = "wasm32")]
pub static PENDING_CLICK: std::sync::Mutex<Option<ClickTarget>> = std::sync::Mutex::new(None);

/// Test hook: set the pending click target.
#[cfg(target_arch = "wasm32")]
pub fn set_pending_click(target: ClickTarget) {
    if let Ok(mut slot) = PENDING_CLICK.lock() {
        *slot = Some(target);
    }
}

/// Test hook: take the pending click target, if any.
#[cfg(target_arch = "wasm32")]
pub fn take_pending_click() -> Option<ClickTarget> {
    PENDING_CLICK.lock().ok().and_then(|mut slot| slot.take())
}