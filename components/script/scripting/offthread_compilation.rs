/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

//! Compiling scripts without blocking the script thread.

use std::marker::PhantomData;
use std::mem::MaybeUninit;
use std::sync::LazyLock;

use js::glue::CompileGlobalScriptToStencil_C;
use js::jsapi::JS::{
    CompileModuleScriptToStencil2, FrontendContext as RawFrontendContext, PrepareForInstantiate,
    ReadOnlyCompileOptions, SourceText, Stencil as RawStencil,
};
use js::jsapi::{already_AddRefed, mozilla};
use js::offthread::{CompilationResult, FrontendContext, InstantiationStorage};
use js::rust::{OwningCompileOptionsWrapper, Stencil, transform_str_to_source_text};
use servo_base::threadboost::{BoostAffinity, ThreadPriority, boost_thread};

/// Handing over a smaller source takes longer than compiling it.
pub(crate) const MINIMUM_OFF_THREAD_SOURCE_LENGTH: usize = 4096;

/// How much of the stack the compiler can use for deeply nested sources.
const STACK_QUOTA: usize = 4 * 1024 * 1024;

static COMPILATION_THREADS: LazyLock<Option<rayon::ThreadPool>> = LazyLock::new(|| {
    let threads = std::thread::available_parallelism().map_or(1, |count| count.get() / 2);
    rayon::ThreadPoolBuilder::new()
        .thread_name(|index| format!("ModuleCompile#{index}"))
        .stack_size(STACK_QUOTA + 256 * 1024)
        .num_threads(threads.clamp(1, 4))
        .start_handler(|_| boost_thread(ThreadPriority::Elevated, BoostAffinity::No))
        .build()
        .ok()
});

/// What `CompileModuleScriptToStencil` returns.
///
/// The C++ type `already_AddRefed` is as large as a pointer. It is trivial and returned in a
/// register with the Itanium C++ ABI unless the engine is built with debug assertions. With
/// the Microsoft C++ ABI it is always returned via a hidden pointer to memory of the caller,
/// because it has constructors. The generated binding expects a register everywhere. Plain
/// types that are too large for registers are also returned via such a pointer, so that the
/// padding here selects that convention. The callee only initializes the first field.
#[repr(C)]
struct ReturnedStencil {
    pointer: *mut RawStencil,
    #[cfg(any(target_env = "msvc", feature = "debugmozjs"))]
    _padding: std::mem::MaybeUninit<[usize; 3]>,
}

type CompileModule = unsafe extern "C" fn(
    *mut RawFrontendContext,
    *const ReadOnlyCompileOptions,
    *mut SourceText<mozilla::Utf8Unit>,
) -> ReturnedStencil;

#[derive(Clone, Copy, PartialEq)]
pub(crate) enum SourceKind {
    Classic,
    Module,
}

/// Compile a script and call the callback with the result, usually on another thread.
#[expect(unsafe_code)]
pub(crate) fn compile_off_thread(
    kind: SourceKind,
    options: *const ReadOnlyCompileOptions,
    source: String,
    callback: impl FnOnce(CompilationResult) + Send + 'static,
) {
    let fc = FrontendContext::new(None);
    let compile_options = OwningCompileOptionsWrapper::new_for_fc(&fc, options);
    let compile = move |stack_quota: Option<usize>| {
        if let Some(stack_quota) = stack_quota {
            fc.set_stack_quota(stack_quota);
        }
        let mut storage = InstantiationStorage::default();
        let mut source = transform_str_to_source_text(&source);
        // Safety: See `ReturnedStencil`. The source and the options outlive this call.
        let stencil = unsafe {
            if kind == SourceKind::Classic {
                let mut stencil = MaybeUninit::uninit();
                CompileGlobalScriptToStencil_C(
                    *fc,
                    compile_options.read_only(),
                    &mut source,
                    stencil.as_mut_ptr(),
                );
                Stencil::from_raw(stencil.assume_init())
            } else {
                let compile_module: CompileModule =
                    std::mem::transmute(CompileModuleScriptToStencil2 as *const ());
                let returned = compile_module(*fc, compile_options.read_only(), &mut source);
                Stencil::from_raw(already_AddRefed {
                    _phantom_0: PhantomData,
                    mRawPtr: returned.pointer,
                })
            }
        };
        let is_ready = !stencil.is_null() &&
            unsafe { PrepareForInstantiate(*fc, *stencil, storage.as_mut_ptr()) };
        callback(CompilationResult {
            stencil: is_ready.then_some(stencil),
            storage,
            fc,
            compile_options,
        });
    };
    match &*COMPILATION_THREADS {
        Some(threads) => threads.spawn(move || compile(Some(STACK_QUOTA))),
        None => compile(None),
    }
}
