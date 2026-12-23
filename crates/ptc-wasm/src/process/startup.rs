//! An install always preflights the native runtime. Only an authorized
//! request can start on portable bytecode while native compilation finishes.
use super::*;
use crate::{
    wasm_module::{PortableProgram, ProcessModule},
    WasmModuleHost,
};
use agistack_plugin_abi::PluginManifestV2;
use futures::future::BoxFuture;
use serde_json::Value;
use std::{sync::Arc, time::Duration};
use tokio::sync::oneshot;
use wasmtime::{Engine, Error, Result};

pub(super) enum Mode {
    Preflight,
    Request {
        empty_cache: bool,
    },
    #[cfg(test)]
    Portable,
}

pub(super) struct Running {
    pub module: ProcessModule,
    pub promotion: Option<BoxFuture<'static, Result<ProcessModule>>>,
    pub cold_compile: bool,
}

impl Running {
    fn ready(module: ProcessModule) -> Self {
        Self {
            module,
            promotion: None,
            cold_compile: false,
        }
    }
}

struct Source {
    bytes: Vec<u8>,
    manifest: PluginManifestV2,
    engine: &'static Engine,
    settings: Value,
}

impl Source {
    fn compile(&self) -> Result<WasmModuleHost> {
        WasmModuleHost::compile_process(&self.bytes, self.manifest.clone(), self.engine)
    }

    fn bytecode(&self) -> Result<PortableProgram> {
        PortableProgram::compile(&self.bytes, self.manifest.clone(), self.engine)
    }

    async fn background<T: Send + 'static>(
        self: &Arc<Self>,
        compile: fn(&Self) -> Result<T>,
    ) -> Result<T> {
        let (send, recv) = oneshot::channel();
        let source = self.clone();
        // At most one compilation per engine. A losing compiler cannot
        // hold the Tokio runtime open on shutdown or activate a guest.
        std::thread::Builder::new()
            .name("plugin-compiler".into())
            .spawn(move || {
                #[cfg(target_os = "linux")]
                let _ = rustix::process::setpriority_process(None, 10);
                let _ = send.send(compile(&source));
            })
            .map_err(|_| Error::msg("cannot start plugin compiler"))?;
        recv.await.map_err(|_| Error::msg("compiler exited"))?
    }

    async fn native(self: Arc<Self>) -> Result<ProcessModule> {
        let code = self.background(Self::compile).await?;
        ProcessModule::new(code, self.settings.clone()).await
    }

    async fn portable(self: &Arc<Self>, racing: bool) -> Result<ProcessModule> {
        // While racing, synchronous translation on the reactor would block
        // receipt of a native cache hit for the entire translation.
        let program = if racing {
            self.background(Self::bytecode).await?
        } else {
            self.bytecode()?
        };
        ProcessModule::portable(program, self.settings.clone()).await
    }

    async fn request(self: Arc<Self>, empty_cache: bool) -> Result<Running> {
        let mut native = Box::pin(self.clone().native());
        if !empty_cache {
            // Prefer an existing machine-code cache entry. A populated cache
            // can still miss for this exact module, engine or CPU.
            if let Ok(result) = tokio::time::timeout(Duration::from_millis(50), &mut native).await {
                return result.map(Running::ready);
            }
        }
        let portable = self.portable(!empty_cache);
        tokio::pin!(portable);
        let first = tokio::select! {
            biased;
            result = &mut native, if !empty_cache => return result.map(Running::ready),
            result = &mut portable => result,
        };
        match first {
            Ok(module) => Ok(Running {
                module,
                promotion: Some(native),
                cold_compile: empty_cache,
            }),
            // Unsupported features or initialization limits use the original
            // runtime. No invocation or authorized callback has happened yet.
            Err(_) => native.await.map(Running::ready),
        }
    }
}

pub(super) async fn prepare(
    frame: HostFrame,
    engine: &'static Engine,
    mode: Mode,
) -> Result<Option<Running>> {
    let (manifest, encoded, settings) = match frame {
        HostFrame::Init {
            version: VERSION,
            manifest,
            wasm,
            config,
        } => (manifest, wasm, Some(config)),
        HostFrame::Validate {
            version: VERSION,
            manifest,
            wasm,
        } => (manifest, wasm, None),
        _ => return Err(Error::msg("invalid plugin host handshake")),
    };
    if !manifest.runtime.is_process() {
        return Err(Error::msg("invalid process module"));
    }
    let bytes = decode_wasm(&encoded).map_err(|_| Error::msg("invalid module encoding"))?;
    let Some(settings) = settings else {
        // Validate never instantiates guest code.
        WasmModuleHost::compile_process(&bytes, *manifest, engine)?;
        return Ok(None);
    };
    let source = Source {
        bytes,
        manifest: *manifest,
        engine,
        settings,
    };
    let running = match mode {
        Mode::Preflight => {
            Running::ready(ProcessModule::new(source.compile()?, source.settings).await?)
        }
        Mode::Request { empty_cache } => Arc::new(source).request(empty_cache).await?,
        #[cfg(test)]
        Mode::Portable => Running::ready(Arc::new(source).portable(false).await?),
    };
    Ok(Some(running))
}
