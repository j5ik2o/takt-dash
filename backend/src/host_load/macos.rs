//! macOS 向けのホスト負荷採取実装。
//!
//! 外部プロセスを起動せず、`libc`（`getloadavg` / `sysctlbyname` / `sysconf`）および
//! Darwin `libSystem` 標準リンクの Mach API（`host_statistics` / `host_statistics64`）を
//! 最小限の手書き `extern "C"` / `#[repr(C)]` 宣言で呼び出す。

use std::{ffi::CStr, mem};

use super::{compute_memory_used_bytes, CpuTicks, HostLoadError, HostLoadSampler, RawHostMetrics};

type KernReturn = libc::c_int;
type MachPort = u32;
type HostFlavor = libc::c_int;
type MachMsgTypeNumber = u32;

const KERN_SUCCESS: KernReturn = 0;
const HOST_CPU_LOAD_INFO: HostFlavor = 3;
const HOST_VM_INFO64: HostFlavor = 4;
const HOST_CPU_LOAD_INFO_COUNT: MachMsgTypeNumber = 4;
const HOST_VM_INFO64_REV1_COUNT: MachMsgTypeNumber = 38;

#[repr(C)]
#[derive(Default)]
struct HostCpuLoadInfoData {
  cpu_ticks: [u32; 4],
}

/// `<mach/vm_statistics.h>` の `struct vm_statistics64`（rev1 末尾・152 バイト・パディングなし）。
///
/// `host_statistics64` は呼び出し側が渡した `count`（`HOST_VM_INFO64_REV1_COUNT = 38`）までの
/// 先頭フィールドのみを書き込むバージョン付き ABI 契約を持つ。
#[repr(C)]
#[derive(Default)]
struct VmStatistics64Rev1 {
  free_count: u32,
  active_count: u32,
  inactive_count: u32,
  wire_count: u32,
  zero_fill_count: u64,
  reactivations: u64,
  pageins: u64,
  pageouts: u64,
  faults: u64,
  cow_faults: u64,
  lookups: u64,
  hits: u64,
  purges: u64,
  purgeable_count: u32,
  speculative_count: u32,
  decompressions: u64,
  compressions: u64,
  swapins: u64,
  swapouts: u64,
  compressor_page_count: u32,
  throttled_count: u32,
  external_page_count: u32,
  internal_page_count: u32,
  total_uncompressed_pages_in_compressor: u64,
}

const _: () = assert!(mem::size_of::<HostCpuLoadInfoData>() == 16);
const _: () = assert!(mem::size_of::<VmStatistics64Rev1>() == 152);
const _: () =
  assert!(mem::size_of::<VmStatistics64Rev1>() / mem::size_of::<u32>() == HOST_VM_INFO64_REV1_COUNT as usize);

extern "C" {
  static mach_task_self_: MachPort;
  fn mach_host_self() -> MachPort;
  fn mach_port_deallocate(task: MachPort, name: MachPort) -> KernReturn;
  fn host_statistics(
    host_priv: MachPort,
    flavor: HostFlavor,
    host_info_out: *mut libc::c_int,
    host_info_out_cnt: *mut MachMsgTypeNumber,
  ) -> KernReturn;
  fn host_statistics64(
    host_priv: MachPort,
    flavor: HostFlavor,
    host_info64_out: *mut libc::c_int,
    host_info64_out_cnt: *mut MachMsgTypeNumber,
  ) -> KernReturn;
}

/// `mach_host_self()` で取得したホストポートの RAII ガード。Drop で必ず解放する。
struct MachHostPort(MachPort);

impl MachHostPort {
  fn acquire() -> Self {
    // SAFETY: `mach_host_self` は引数なしで呼び出せる Darwin 標準関数で、呼び出し元が
    // 解放責務を負う Mach ポートを返す。解放は `Drop` で必ず実行する。
    Self(unsafe { mach_host_self() })
  }

  fn raw(&self) -> MachPort {
    self.0
  }
}

impl Drop for MachHostPort {
  fn drop(&mut self) {
    // SAFETY: `mach_task_self_` と `self.0` は同一プロセスで取得した有効な Mach ポートであり、
    // `Drop` で 1 回だけ解放する。
    unsafe {
      let _ = mach_port_deallocate(mach_task_self_, self.0);
    }
  }
}

/// macOS カーネル API によるホスト負荷サンプラ。
#[derive(Debug, Default)]
pub struct MacOsHostLoadSampler;

impl HostLoadSampler for MacOsHostLoadSampler {
  fn sample_raw(&mut self) -> Result<RawHostMetrics, HostLoadError> {
    let load_avg = read_load_avg()?;
    let cpu_logical_cores = read_logical_cpus()?;
    let memory_total_bytes = read_memsize()?;
    let page_size = read_page_size()?;
    let host = MachHostPort::acquire();
    let cpu_ticks = read_cpu_ticks(&host)?;
    let vm = read_vm_stats(&host)?;
    let memory_used_bytes = compute_memory_used_bytes(
      vm.internal_page_count,
      vm.purgeable_count,
      vm.wire_count,
      vm.compressor_page_count,
      page_size,
      memory_total_bytes,
    );
    Ok(RawHostMetrics {
      cpu_ticks: Some(cpu_ticks),
      memory_used_bytes,
      memory_total_bytes,
      load_avg,
      cpu_logical_cores,
    })
  }
}

fn read_load_avg() -> Result<[f64; 3], HostLoadError> {
  let mut buf = [0.0_f64; 3];
  // SAFETY: `buf` は長さ 3 の有効な `f64` 配列であり、要素数 3 を渡している。
  let count = unsafe { libc::getloadavg(buf.as_mut_ptr(), 3) };
  if count < 3 || buf.iter().any(|value| !value.is_finite() || *value < 0.0) {
    return Err(HostLoadError::LoadAvgFailed);
  }
  Ok(buf)
}

fn read_sysctl_i32(name: &CStr) -> Result<i32, HostLoadError> {
  let mut value: i32 = 0;
  let mut len = mem::size_of::<i32>();
  // SAFETY: `name` は NUL 終端文字列、`&mut value` は `len` バイトの書き込み可能な領域。
  let ret = unsafe {
    libc::sysctlbyname(
      name.as_ptr(),
      (&mut value as *mut i32).cast::<libc::c_void>(),
      &mut len,
      std::ptr::null_mut(),
      0,
    )
  };
  if ret != 0 || len != mem::size_of::<i32>() {
    return Err(HostLoadError::SysctlFailed);
  }
  Ok(value)
}

fn read_logical_cpus() -> Result<u32, HostLoadError> {
  let raw = read_sysctl_i32(c"hw.logicalcpu").or_else(|_| read_sysctl_i32(c"hw.ncpu"))?;
  if raw <= 0 {
    return Err(HostLoadError::SysctlFailed);
  }
  u32::try_from(raw).map_err(|_| HostLoadError::SysctlFailed)
}

fn read_memsize() -> Result<u64, HostLoadError> {
  let mut value: u64 = 0;
  let mut len = mem::size_of::<u64>();
  // SAFETY: `"hw.memsize"` は NUL 終端文字列、`&mut value` は `len` バイトの書き込み可能な領域。
  let ret = unsafe {
    libc::sysctlbyname(
      c"hw.memsize".as_ptr(),
      (&mut value as *mut u64).cast::<libc::c_void>(),
      &mut len,
      std::ptr::null_mut(),
      0,
    )
  };
  if ret != 0 || len != mem::size_of::<u64>() || value == 0 {
    return Err(HostLoadError::SysctlFailed);
  }
  Ok(value)
}

fn read_page_size() -> Result<u64, HostLoadError> {
  // SAFETY: `sysconf(_SC_PAGESIZE)` はスレッド安全な POSIX 呼び出し。
  let raw = unsafe { libc::sysconf(libc::_SC_PAGESIZE) };
  if raw <= 0 {
    return Err(HostLoadError::PageSizeFailed);
  }
  u64::try_from(raw).map_err(|_| HostLoadError::PageSizeFailed)
}

fn read_cpu_ticks(host: &MachHostPort) -> Result<CpuTicks, HostLoadError> {
  let mut info = HostCpuLoadInfoData::default();
  let mut count = HOST_CPU_LOAD_INFO_COUNT;
  // SAFETY: `info` は 16 バイト（`integer_t` 4 個分）の `#[repr(C)]` 構造体であり、
  // `count = HOST_CPU_LOAD_INFO_COUNT (4)` と一致する。
  let ret = unsafe {
    host_statistics(
      host.raw(),
      HOST_CPU_LOAD_INFO,
      (&mut info as *mut HostCpuLoadInfoData).cast::<libc::c_int>(),
      &mut count,
    )
  };
  if ret != KERN_SUCCESS || count < HOST_CPU_LOAD_INFO_COUNT {
    return Err(HostLoadError::CpuStatsFailed);
  }
  Ok(CpuTicks {
    user:   info.cpu_ticks[0],
    system: info.cpu_ticks[1],
    idle:   info.cpu_ticks[2],
    nice:   info.cpu_ticks[3],
  })
}

fn read_vm_stats(host: &MachHostPort) -> Result<VmStatistics64Rev1, HostLoadError> {
  let mut info = VmStatistics64Rev1::default();
  let mut count = HOST_VM_INFO64_REV1_COUNT;
  // SAFETY: `info` は 152 バイト（`integer_t` 38 個分）の `#[repr(C)]` 構造体であり、
  // `count = HOST_VM_INFO64_REV1_COUNT (38)` を超えて書き込まれない。
  let ret = unsafe {
    host_statistics64(
      host.raw(),
      HOST_VM_INFO64,
      (&mut info as *mut VmStatistics64Rev1).cast::<libc::c_int>(),
      &mut count,
    )
  };
  if ret != KERN_SUCCESS || count < HOST_VM_INFO64_REV1_COUNT {
    return Err(HostLoadError::VmStatsFailed);
  }
  Ok(info)
}
