//! 按需动态加载组件包内的 ONNX Runtime（`onnxruntime.dll`）并执行单输入/单输出浮点模型。
//!
//! 为什么不引入 `ort` 等第三方绑定 crate：组件包已经固定携带 ONNX Runtime 1.20.1 的官方 DLL，
//! 我们只需要 C API 里很小的一个子集（创建会话、一次 Run、读取输出张量）。直接通过
//! `LoadLibraryEx` + `GetProcAddress` 调用 DLL，可以零新增依赖、让主程序在未安装组件包时完全
//! 不依赖 ORT，也避免静态链接绑定库带来的版本锁定。
//!
//! 函数指针按 ONNX Runtime 1.20.1 的头文件顺序取槽位；`OrtApi` 只增不改，因此固定槽位在
//! 同版本及后续兼容版本中保持稳定。模型句柄与 `OrtValue`/`OrtTensorTypeAndShapeInfo` 均用
//! RAII 守卫释放，任何一步失败都会连同已创建的 ORT 对象与 DLL 句柄一起清理。
//!
//! 线程安全：`OrtRuntime` 在构造完成后只读；`OrtSession` 的 `Run` 在 ORT 内部是线程安全的，
//! 这里声明 `Send + Sync` 供识别引擎跨线程复用。

use std::ffi::{c_char, c_void, CStr};
use std::os::windows::ffi::OsStrExt;
use std::path::Path;
use std::sync::Arc;

use anyhow::{anyhow, bail, Context, Result};
use windows::core::{PCSTR, PCWSTR};
use windows::Win32::Foundation::{FreeLibrary, HMODULE};
use windows::Win32::System::LibraryLoader::{
    GetProcAddress, LoadLibraryExW, LOAD_WITH_ALTERED_SEARCH_PATH,
};

/// `ORT_API_VERSION`（onnxruntime 1.20.1 头文件）。
const ORT_API_VERSION: u32 = 20;

// `struct OrtApi` 中所需函数指针的槽位（按 onnxruntime_c_api.h 1.20.1 顺序）。
const IDX_GET_ERROR_MESSAGE: usize = 2;
const IDX_CREATE_ENV: usize = 3;
const IDX_CREATE_SESSION: usize = 7;
const IDX_RUN: usize = 9;
const IDX_CREATE_SESSION_OPTIONS: usize = 10;
const IDX_SET_SESSION_GRAPH_OPTIMIZATION_LEVEL: usize = 23;
const IDX_SET_INTRA_OP_NUM_THREADS: usize = 24;
const IDX_SET_INTER_OP_NUM_THREADS: usize = 25;
const IDX_CREATE_TENSOR_WITH_DATA_AS_ORT_VALUE: usize = 49;
const IDX_GET_TENSOR_MUTABLE_DATA: usize = 51;
const IDX_GET_DIMENSIONS_COUNT: usize = 61;
const IDX_GET_DIMENSIONS: usize = 62;
const IDX_GET_TENSOR_SHAPE_ELEMENT_COUNT: usize = 64;
const IDX_GET_TENSOR_TYPE_AND_SHAPE: usize = 65;
const IDX_CREATE_CPU_MEMORY_INFO: usize = 69;
const IDX_RELEASE_ENV: usize = 92;
const IDX_RELEASE_STATUS: usize = 93;
const IDX_RELEASE_MEMORY_INFO: usize = 94;
const IDX_RELEASE_SESSION: usize = 95;
const IDX_RELEASE_VALUE: usize = 96;
const IDX_RELEASE_TENSOR_TYPE_AND_SHAPE_INFO: usize = 99;
const IDX_RELEASE_SESSION_OPTIONS: usize = 100;

/// `OrtLoggingLevel::ORT_LOGGING_LEVEL_WARNING`
const ORT_LOGGING_LEVEL_WARNING: i32 = 2;
/// `OrtAllocatorType::OrtArenaAllocator`
const ORT_ARENA_ALLOCATOR: i32 = 1;
/// `OrtMemType::OrtMemTypeDefault`
const ORT_MEM_TYPE_DEFAULT: i32 = 0;
/// `ONNXTensorElementDataType::ONNX_TENSOR_ELEMENT_DATA_TYPE_FLOAT`
const ONNX_TENSOR_FLOAT: i32 = 1;
/// `GraphOptimizationLevel::ORT_ENABLE_ALL`
const ORT_ENABLE_ALL: i32 = 99;

const INPUT_NAME: &[u8] = b"x\0";
const OUTPUT_NAME: &[u8] = b"fetch_name_0\0";

type StatusPtr = *mut c_void;
type FnGetErrorMessage = unsafe extern "system" fn(*const c_void) -> *const c_char;
type FnRelease = unsafe extern "system" fn(*mut c_void);
type FnCreateEnv =
    unsafe extern "system" fn(i32, *const c_char, *mut *mut c_void) -> StatusPtr;
type FnCreateSessionOptions = unsafe extern "system" fn(*mut *mut c_void) -> StatusPtr;
type FnSetInt = unsafe extern "system" fn(*mut c_void, i32) -> StatusPtr;
type FnCreateSession = unsafe extern "system" fn(
    *const c_void,
    *const u16,
    *const c_void,
    *mut *mut c_void,
) -> StatusPtr;
type FnCreateCpuMemoryInfo =
    unsafe extern "system" fn(i32, i32, *mut *mut c_void) -> StatusPtr;
type FnCreateTensor = unsafe extern "system" fn(
    *const c_void,
    *mut c_void,
    usize,
    *const i64,
    usize,
    i32,
    *mut *mut c_void,
) -> StatusPtr;
type FnRun = unsafe extern "system" fn(
    *mut c_void,
    *const c_void,
    *const *const c_char,
    *const *const c_void,
    usize,
    *const *const c_char,
    usize,
    *mut *mut c_void,
) -> StatusPtr;
type FnGetMutableData =
    unsafe extern "system" fn(*mut c_void, *mut *mut c_void) -> StatusPtr;
type FnGetTensorTypeAndShape =
    unsafe extern "system" fn(*const c_void, *mut *mut c_void) -> StatusPtr;
type FnGetSize = unsafe extern "system" fn(*const c_void, *mut usize) -> StatusPtr;
type FnGetDimensions =
    unsafe extern "system" fn(*const c_void, *mut i64, usize) -> StatusPtr;

#[repr(C)]
struct OrtApiBase {
    get_api: unsafe extern "system" fn(u32) -> *const c_void,
    get_version_string: unsafe extern "system" fn() -> *const c_char,
}

/// `OrtApi` 函数指针表；仅保存基址，按槽位读取所需函数。
#[derive(Clone, Copy)]
struct Api(*const c_void);
unsafe impl Send for Api {}
unsafe impl Sync for Api {}

impl Api {
    unsafe fn func<T: Copy>(self, idx: usize) -> T {
        std::ptr::read((self.0 as *const usize).add(idx) as *const T)
    }

    /// 将 `OrtStatus*` 转成 `Result`；成功（空指针）直接返回，失败时读取并释放状态对象。
    unsafe fn status(self, status: StatusPtr) -> Result<()> {
        if status.is_null() {
            return Ok(());
        }
        let get_msg: FnGetErrorMessage = self.func(IDX_GET_ERROR_MESSAGE);
        let msg_ptr = get_msg(status);
        let msg = if msg_ptr.is_null() {
            "未知 ONNX Runtime 错误".to_string()
        } else {
            CStr::from_ptr(msg_ptr).to_string_lossy().into_owned()
        };
        let release: FnRelease = self.func(IDX_RELEASE_STATUS);
        release(status);
        Err(anyhow!(msg))
    }

    unsafe fn release(self, idx: usize, ptr: *mut c_void) {
        if !ptr.is_null() {
            let f: FnRelease = self.func(idx);
            f(ptr);
        }
    }
}

struct LibGuard(HMODULE);
impl Drop for LibGuard {
    fn drop(&mut self) {
        unsafe {
            let _ = FreeLibrary(self.0);
        }
    }
}
impl LibGuard {
    fn into_raw(self) -> HMODULE {
        let h = self.0;
        std::mem::forget(self);
        h
    }
}

struct EnvGuard {
    api: Api,
    ptr: *mut c_void,
}
impl Drop for EnvGuard {
    fn drop(&mut self) {
        unsafe { self.api.release(IDX_RELEASE_ENV, self.ptr) };
    }
}
impl EnvGuard {
    fn into_raw(self) -> *mut c_void {
        let p = self.ptr;
        std::mem::forget(self);
        p
    }
}

struct MemInfoGuard {
    api: Api,
    ptr: *mut c_void,
}
impl Drop for MemInfoGuard {
    fn drop(&mut self) {
        unsafe { self.api.release(IDX_RELEASE_MEMORY_INFO, self.ptr) };
    }
}
impl MemInfoGuard {
    fn into_raw(self) -> *mut c_void {
        let p = self.ptr;
        std::mem::forget(self);
        p
    }
}

struct ValueGuard {
    api: Api,
    ptr: *mut c_void,
}
impl Drop for ValueGuard {
    fn drop(&mut self) {
        unsafe { self.api.release(IDX_RELEASE_VALUE, self.ptr) };
    }
}

struct TensorInfoGuard {
    api: Api,
    ptr: *mut c_void,
}
impl Drop for TensorInfoGuard {
    fn drop(&mut self) {
        unsafe {
            self.api
                .release(IDX_RELEASE_TENSOR_TYPE_AND_SHAPE_INFO, self.ptr)
        };
    }
}

struct SessionOptionsGuard {
    api: Api,
    ptr: *mut c_void,
}
impl Drop for SessionOptionsGuard {
    fn drop(&mut self) {
        unsafe {
            self.api
                .release(IDX_RELEASE_SESSION_OPTIONS, self.ptr)
        };
    }
}

/// 已加载的 ONNX Runtime 运行时：保留 DLL 句柄、`OrtEnv` 与 CPU `OrtMemoryInfo`。
pub(crate) struct OrtRuntime {
    api: Api,
    env: *mut c_void,
    memory_info: *mut c_void,
    module: HMODULE,
    version: String,
}

// 所有句柄在构造后只读，ORT 的 Env/MemoryInfo 可并发使用。
unsafe impl Send for OrtRuntime {}
unsafe impl Sync for OrtRuntime {}

impl Drop for OrtRuntime {
    fn drop(&mut self) {
        unsafe {
            self.api.release(IDX_RELEASE_MEMORY_INFO, self.memory_info);
            self.api.release(IDX_RELEASE_ENV, self.env);
            let _ = FreeLibrary(self.module);
        }
    }
}

impl OrtRuntime {
    /// 加载指定路径的 `onnxruntime.dll` 并创建共享运行时。
    pub(crate) fn load(dll_path: &Path) -> Result<Self> {
        let wide: Vec<u16> = dll_path
            .as_os_str()
            .encode_wide()
            .chain(std::iter::once(0))
            .collect();
        unsafe {
            let module = LoadLibraryExW(PCWSTR(wide.as_ptr()), None, LOAD_WITH_ALTERED_SEARCH_PATH)
                .with_context(|| format!("加载组件包 onnxruntime.dll 失败: {}", dll_path.display()))?;
            let lib = LibGuard(module);

            let sym = GetProcAddress(module, PCSTR::from_raw(c"OrtGetApiBase".as_ptr() as *const u8))
                .ok_or_else(|| anyhow!("onnxruntime.dll 缺少 OrtGetApiBase 导出"))?;
            let get_base: unsafe extern "system" fn() -> *const OrtApiBase =
                std::mem::transmute(sym);
            let base = get_base();
            if base.is_null() {
                bail!("OrtGetApiBase 返回空指针");
            }
            let base = &*base;
            let version_ptr = (base.get_version_string)();
            let version = if version_ptr.is_null() {
                "unknown".to_string()
            } else {
                CStr::from_ptr(version_ptr).to_string_lossy().into_owned()
            };
            let api_ptr = (base.get_api)(ORT_API_VERSION);
            if api_ptr.is_null() {
                bail!(
                    "onnxruntime.dll 版本 {version} 不支持 ORT API v{ORT_API_VERSION}"
                );
            }
            let api = Api(api_ptr);

            let create_env: FnCreateEnv = api.func(IDX_CREATE_ENV);
            let mut env = std::ptr::null_mut();
            let st = create_env(
                ORT_LOGGING_LEVEL_WARNING,
                c"craftools".as_ptr(),
                &mut env,
            );
            api.status(st).context("创建 ONNX Runtime 环境失败")?;
            if env.is_null() {
                bail!("创建 ONNX Runtime 环境返回空指针");
            }
            let env_guard = EnvGuard { api, ptr: env };

            let create_mi: FnCreateCpuMemoryInfo = api.func(IDX_CREATE_CPU_MEMORY_INFO);
            let mut memory_info = std::ptr::null_mut();
            let st = create_mi(ORT_ARENA_ALLOCATOR, ORT_MEM_TYPE_DEFAULT, &mut memory_info);
            api.status(st).context("创建 ONNX Runtime CPU 内存信息失败")?;
            if memory_info.is_null() {
                bail!("创建 ONNX Runtime CPU 内存信息返回空指针");
            }
            let mi_guard = MemInfoGuard {
                api,
                ptr: memory_info,
            };

            Ok(Self {
                api,
                env: env_guard.into_raw(),
                memory_info: mi_guard.into_raw(),
                module: lib.into_raw(),
                version,
            })
        }
    }

    pub(crate) fn version(&self) -> &str {
        &self.version
    }

    /// 创建 CPU 执行会话。`threads` 为 0 时使用 ORT 默认线程数。
    pub(crate) fn create_session(
        self: &Arc<Self>,
        model_path: &Path,
        threads: usize,
    ) -> Result<OrtSession> {
        let wide: Vec<u16> = model_path
            .as_os_str()
            .encode_wide()
            .chain(std::iter::once(0))
            .collect();
        unsafe {
            let create_opts: FnCreateSessionOptions =
                self.api.func(IDX_CREATE_SESSION_OPTIONS);
            let mut opts = std::ptr::null_mut();
            let st = create_opts(&mut opts);
            self.api
                .status(st)
                .context("创建 ONNX Runtime 会话选项失败")?;
            if opts.is_null() {
                bail!("创建 ONNX Runtime 会话选项返回空指针");
            }
            let opts_guard = SessionOptionsGuard {
                api: self.api,
                ptr: opts,
            };

            if threads > 0 {
                let t = threads.min(i32::MAX as usize) as i32;
                let set_intra: FnSetInt = self.api.func(IDX_SET_INTRA_OP_NUM_THREADS);
                self.api
                    .status(set_intra(opts_guard.ptr, t))
                    .context("设置 ONNX Runtime intra-op 线程数失败")?;
                let set_inter: FnSetInt = self.api.func(IDX_SET_INTER_OP_NUM_THREADS);
                self.api
                    .status(set_inter(opts_guard.ptr, 1))
                    .context("设置 ONNX Runtime inter-op 线程数失败")?;
            }
            let set_graph: FnSetInt = self.api.func(IDX_SET_SESSION_GRAPH_OPTIMIZATION_LEVEL);
            self.api
                .status(set_graph(opts_guard.ptr, ORT_ENABLE_ALL))
                .context("设置 ONNX Runtime 图优化级别失败")?;

            let create_session: FnCreateSession = self.api.func(IDX_CREATE_SESSION);
            let mut session = std::ptr::null_mut();
            let st = create_session(
                self.env,
                wide.as_ptr(),
                opts_guard.ptr,
                &mut session,
            );
            self.api
                .status(st)
                .with_context(|| format!("加载 ONNX 模型失败: {}", model_path.display()))?;
            if session.is_null() {
                bail!("加载 ONNX 模型返回空会话: {}", model_path.display());
            }
            Ok(OrtSession {
                runtime: Arc::clone(self),
                ptr: session,
            })
        }
    }
}

/// 单个模型会话；输入名固定为 `x`，输出名固定为 `fetch_name_0`（组件包内 PP-OCRv6 模型契约）。
pub(crate) struct OrtSession {
    runtime: Arc<OrtRuntime>,
    ptr: *mut c_void,
}

// `OrtSession::run` 每次调用只使用局部输入/输出张量；ORT 允许并发调用同一个会话。
unsafe impl Send for OrtSession {}
unsafe impl Sync for OrtSession {}

impl Drop for OrtSession {
    fn drop(&mut self) {
        unsafe { self.runtime.api.release(IDX_RELEASE_SESSION, self.ptr) };
    }
}

impl OrtSession {
    /// 执行一次浮点模型推理，返回输出张量形状与按行优先展开的数据拷贝。
    pub(crate) fn run(&self, shape: &[i64], data: &mut [f32]) -> Result<(Vec<i64>, Vec<f32>)> {
        let expected: i64 = shape.iter().try_fold(1i64, |acc, &d| {
            if d <= 0 {
                None
            } else {
                acc.checked_mul(d)
            }
        }).ok_or_else(|| anyhow!("无效的输入张量形状: {shape:?}"))?;
        if expected as usize != data.len() {
            bail!(
                "输入张量元素数不匹配: 形状 {shape:?} 期望 {expected}，实际 {}",
                data.len()
            );
        }
        let api = self.runtime.api;
        unsafe {
            let create_tensor: FnCreateTensor =
                api.func(IDX_CREATE_TENSOR_WITH_DATA_AS_ORT_VALUE);
            let mut input = std::ptr::null_mut();
            let st = create_tensor(
                self.runtime.memory_info,
                data.as_mut_ptr() as *mut c_void,
                std::mem::size_of_val(data),
                shape.as_ptr(),
                shape.len(),
                ONNX_TENSOR_FLOAT,
                &mut input,
            );
            api.status(st).context("创建 ONNX 输入张量失败")?;
            if input.is_null() {
                bail!("创建 ONNX 输入张量返回空指针");
            }
            let input_guard = ValueGuard { api, ptr: input };

            let in_names = [INPUT_NAME.as_ptr() as *const c_char];
            let in_values = [input_guard.ptr as *const c_void];
            let out_names = [OUTPUT_NAME.as_ptr() as *const c_char];
            let mut output = std::ptr::null_mut();
            let run: FnRun = api.func(IDX_RUN);
            let st = run(
                self.ptr,
                std::ptr::null(),
                in_names.as_ptr(),
                in_values.as_ptr(),
                1,
                out_names.as_ptr(),
                1,
                &mut output,
            );
            if let Err(e) = api.status(st) {
                if !output.is_null() {
                    api.release(IDX_RELEASE_VALUE, output);
                }
                return Err(e).context("ONNX 模型推理失败");
            }
            if output.is_null() {
                bail!("ONNX 模型推理未返回输出张量");
            }
            let output_guard = ValueGuard { api, ptr: output };

            let get_info: FnGetTensorTypeAndShape = api.func(IDX_GET_TENSOR_TYPE_AND_SHAPE);
            let mut info = std::ptr::null_mut();
            let st = get_info(output_guard.ptr, &mut info);
            api.status(st).context("读取 ONNX 输出张量形状失败")?;
            if info.is_null() {
                bail!("读取 ONNX 输出张量形状返回空指针");
            }
            let info_guard = TensorInfoGuard { api, ptr: info };

            let get_ndim: FnGetSize = api.func(IDX_GET_DIMENSIONS_COUNT);
            let mut ndim = 0usize;
            let st = get_ndim(info_guard.ptr, &mut ndim);
            api.status(st).context("读取 ONNX 输出维度数失败")?;
            if ndim == 0 || ndim > 8 {
                bail!("ONNX 输出维度数异常: {ndim}");
            }
            let mut dims = vec![0i64; ndim];
            let get_dims: FnGetDimensions = api.func(IDX_GET_DIMENSIONS);
            let st = get_dims(info_guard.ptr, dims.as_mut_ptr(), ndim);
            api.status(st).context("读取 ONNX 输出维度失败")?;

            let get_count: FnGetSize = api.func(IDX_GET_TENSOR_SHAPE_ELEMENT_COUNT);
            let mut count = 0usize;
            let st = get_count(info_guard.ptr, &mut count);
            api.status(st).context("读取 ONNX 输出元素数失败")?;
            if let Some(neg) = dims.iter().find(|d| **d < 0) {
                bail!("ONNX 输出包含负数维度 {neg}: {dims:?}");
            }
            let shape_product: usize = dims.iter().try_fold(1usize, |acc, &d| {
                acc.checked_mul(d as usize)
            }).ok_or_else(|| anyhow!("ONNX 输出形状溢出: {dims:?}"))?;
            if shape_product != count {
                bail!(
                    "ONNX 输出元素数与形状不一致: 形状 {dims:?} 乘积 {shape_product}，元素数 {count}"
                );
            }

            let get_data: FnGetMutableData = api.func(IDX_GET_TENSOR_MUTABLE_DATA);
            let mut data_ptr = std::ptr::null_mut();
            let st = get_data(output_guard.ptr, &mut data_ptr);
            api.status(st).context("读取 ONNX 输出数据指针失败")?;
            if data_ptr.is_null() {
                bail!("ONNX 输出数据指针为空");
            }
            let out = std::slice::from_raw_parts(data_ptr as *const f32, count).to_vec();
            Ok((dims, out))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn loading_a_missing_dll_reports_a_contextual_error() {
        let err = OrtRuntime::load(Path::new("Z:/definitely/missing/onnxruntime.dll"))
            .err()
            .expect("missing dll must fail");
        let msg = format!("{err:#}");
        assert!(msg.contains("onnxruntime.dll"), "unexpected error: {msg}");
    }
}
