//! NAPI-RS v3 leak-free weak `ThreadsafeFunction` bridge for custom JS embedders.
//!
//! Supports BOTH synchronous JS callbacks returning `Array<Float32Array | number[]>`
//! and asynchronous JS callbacks returning `Promise<Array<Float32Array | number[]>>`,
//! without requiring a Tokio runtime.
//!
//! Because [`mnemo_engine::Embedder::embed`] is synchronous and invoked from libuv
//! worker threads inside [`crate::error::AsyncWork`], calling back onto the JS
//! thread via a weak `ThreadsafeFunction` and waiting on a bounded channel never
//! blocks the Node.js event loop. A `ThreadId` guard refuses accidental re-entrant
//! calls from the JS main thread so deadlock is impossible by construction.

use std::sync::mpsc;
use std::thread::ThreadId;

use mnemo_engine::{Embedder, EmbedderIdentity, MnemoError};
use napi::bindgen_prelude::*;
use napi::threadsafe_function::{ThreadsafeFunction, ThreadsafeFunctionCallMode};

use crate::types::VectorInput;

type WeakEmbedTsfn = ThreadsafeFunction<
    FnArgs<(Vec<String>,)>,
    Unknown<'static>,
    FnArgs<(Vec<String>,)>,
    Status,
    false,
    true,
>;

/// Rust [`Embedder`] backed by a JavaScript function registered via `setEmbedder`.
pub struct JsEmbedder {
    identity: EmbedderIdentity,
    tsfn: WeakEmbedTsfn,
    query_tsfn: Option<WeakEmbedTsfn>,
    js_thread_id: ThreadId,
}

// `ThreadsafeFunction` is `Send + Sync`; `ThreadId` and `EmbedderIdentity` are `Send + Sync`.
unsafe impl Send for JsEmbedder {}
unsafe impl Sync for JsEmbedder {}

impl JsEmbedder {
    /// Construct a new weak, leak-free JS embedder on the JS main thread.
    pub fn new(
        callback: Function<'_, FnArgs<(Vec<String>,)>, Unknown<'static>>,
        query_callback: Option<Function<'_, FnArgs<(Vec<String>,)>, Unknown<'static>>>,
        identity: EmbedderIdentity,
    ) -> Result<Self> {
        let tsfn = callback
            .build_threadsafe_function::<FnArgs<(Vec<String>,)>>()
            .weak::<true>()
            .callee_handled::<false>()
            .build()?;
        let query_tsfn = match query_callback {
            Some(qcb) => Some(
                qcb.build_threadsafe_function::<FnArgs<(Vec<String>,)>>()
                    .weak::<true>()
                    .callee_handled::<false>()
                    .build()?,
            ),
            None => None,
        };
        Ok(Self {
            identity,
            tsfn,
            query_tsfn,
            js_thread_id: std::thread::current().id(),
        })
    }

    fn invoke(&self, tsfn: &WeakEmbedTsfn, texts: &[&str]) -> mnemo_engine::Result<Vec<Vec<f32>>> {
        if std::thread::current().id() == self.js_thread_id {
            return Err(MnemoError::Invalid(
                "custom JS embedder cannot be invoked synchronously on the JS main thread; use an async method".into(),
            ));
        }

        let owned: Vec<String> = texts.iter().map(|s| (*s).to_string()).collect();
        let expected_len = owned.len();
        let expected_dim = self.identity.dimensions;
        let (tx, rx) = mpsc::sync_channel::<std::result::Result<Vec<Vec<f32>>, String>>(1);
        let tx_call = tx.clone();
        // RB-027.2: drop the local sender immediately so `rx.recv()` returns
        // `Err(RecvError)` instead of hanging forever if all callback clones drop.
        drop(tx);

        let status = tsfn.call_with_return_value(
            FnArgs::from((owned,)),
            ThreadsafeFunctionCallMode::Blocking,
            move |res: Result<Unknown<'static>>, env: Env| {
                match res {
                    Err(e) => {
                        let _ = tx_call.send(Err(format!("JS embedder threw: {e}")));
                    }
                    Ok(val) => {
                        let raw = val.raw();
                        let is_promise = val.is_promise().unwrap_or(false);
                        if is_promise {
                            let promise =
                                PromiseRaw::<Vec<VectorInput>>::new(env.raw(), raw);
                            let tx_ok = tx_call.clone();
                            let tx_err = tx_call.clone();
                            let chained = promise.then(move |ctx| {
                                let converted = convert_vectors(
                                    ctx.value,
                                    expected_len,
                                    expected_dim,
                                );
                                let _ = tx_ok.send(converted);
                                Ok(())
                            });
                            match chained {
                                Ok(p2) => {
                                    if let Err(e) =
                                        p2.catch(move |ctx: CallbackContext<Unknown<'_>>| {
                                            let reason = ctx
                                                .value
                                                .coerce_to_string()
                                                .and_then(|s| s.into_utf8())
                                                .and_then(|u| u.into_owned())
                                                .unwrap_or_else(|_| "Promise rejected".to_string());
                                            let _ = tx_err.send(Err(format!(
                                                "JS embedder promise rejected: {reason}"
                                            )));
                                            Ok(())
                                        })
                                    {
                                        let _ = tx_call.send(Err(format!(
                                            "failed to attach rejection handler to JS embedder promise: {e}"
                                        )));
                                    }
                                }
                                Err(e) => {
                                    let _ = tx_call.send(Err(format!(
                                        "failed to await JS embedder promise: {e}"
                                    )));
                                }
                            }
                        } else {
                            let parsed = unsafe {
                                Vec::<VectorInput>::from_napi_value(env.raw(), raw)
                            };
                            match parsed {
                                Ok(vecs) => {
                                    let _ = tx_call.send(convert_vectors(
                                        vecs,
                                        expected_len,
                                        expected_dim,
                                    ));
                                }
                                Err(e) => {
                                    let _ = tx_call.send(Err(format!(
                                        "JS embedder must return Array<Float32Array | number[]> (or Promise thereof): {e}"
                                    )));
                                }
                            }
                        }
                    }
                }
                Ok(())
            },
        );

        if status != Status::Ok {
            return Err(MnemoError::Invalid(format!(
                "failed to schedule JS embedder callback (status: {status:?})"
            )));
        }

        match rx.recv() {
            Ok(Ok(vecs)) => Ok(vecs),
            Ok(Err(msg)) => Err(MnemoError::Invalid(msg)),
            Err(_) => Err(MnemoError::Invalid(
                "JS embedder channel closed before returning vectors".into(),
            )),
        }
    }
}

fn convert_vectors(
    vecs: Vec<VectorInput>,
    expected_len: usize,
    expected_dim: usize,
) -> std::result::Result<Vec<Vec<f32>>, String> {
    if vecs.len() != expected_len {
        return Err(format!(
            "JS embedder returned {} vectors for {} inputs",
            vecs.len(),
            expected_len
        ));
    }
    let mut out = Vec::with_capacity(vecs.len());
    for v in vecs {
        let f32s = crate::types::extract_vector(v);
        if f32s.len() != expected_dim {
            return Err(format!(
                "JS embedder returned vector of length {}, expected {}",
                f32s.len(),
                expected_dim
            ));
        }
        out.push(f32s);
    }
    Ok(out)
}

impl Embedder for JsEmbedder {
    fn identity(&self) -> EmbedderIdentity {
        self.identity.clone()
    }

    fn embed(&self, texts: &[&str]) -> mnemo_engine::Result<Vec<Vec<f32>>> {
        if texts.is_empty() {
            return Ok(Vec::new());
        }
        self.invoke(&self.tsfn, texts)
    }

    fn embed_query(&self, texts: &[&str]) -> mnemo_engine::Result<Vec<Vec<f32>>> {
        if texts.is_empty() {
            return Ok(Vec::new());
        }
        match &self.query_tsfn {
            Some(q) => self.invoke(q, texts),
            None => self.invoke(&self.tsfn, texts),
        }
    }
}
