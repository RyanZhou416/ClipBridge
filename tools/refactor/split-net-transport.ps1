#!/usr/bin/env pwsh
<#
.SYNOPSIS
    t27（G4a）：把 cb_core/src/net.rs 与 cb_core/src/transport.rs 机械拆分到同名目录模块，
    并把 net/ports.rs 下沉为 transport/ports.rs，使依赖变成 `net -> transport` 单向。

.DESCRIPTION
    零行为变更（纯搬运）：
      - `net.rs`        -> `net/{mod,limits,netcmd,dial,maintenance,broadcast,run,manager}.rs`
      - `transport.rs`  -> `transport/{mod,tls,tuning,socket,engine}.rs`
      - `net/ports.rs`  -> `transport/ports.rs`（全仓唯一引用方是 transport 自己）

    拆分只做三件事：
      1. 按「行区间」搬块（块内文本逐字保留，唯一允许的编辑是脚本里的 $NetEdits/$TransportEdits：
         把跨文件调用的方法/字段放宽为 `pub(super)`，以及 3 处模块路径注释/代码）；
      2. 每个输出文件加一个 prologue（`mod` 声明/`pub use`/必要 `use`），子模块只显式导入自己
         真正使用的名字（不依赖 glob 继承，避免 `-D warnings` 下 unused import 误报）；
      3. `impl NetManager` 的方法按归属文件各自包一层 `impl NetManager { ... }`（方法体缩进不变）。

    正确性校验（脚本内置）：
      - 每个源文件的「头部之后的全部非空行」必须被恰好一个块覆盖（无遗漏、无重叠）；
      - 每个 `$Edits` 行必须落在某个块内且正则必须命中；
      - 生成后重新读盘，与内存里拼出的期望文本逐字节比较。

    用法：
      pwsh tools/refactor/split-net-transport.ps1            # 生成（先校验，再写盘，再复核）
      pwsh tools/refactor/split-net-transport.ps1 -Outline   # 只打印块映射
      pwsh tools/refactor/split-net-transport.ps1 -Verify    # 只复核磁盘（源文件已被删除时用 git HEAD 作基线）

.NOTES
    只为 t27（G4a）服务。不跑任何 cargo；不触碰 session/store/api/crates。
#>
[CmdletBinding()]
param(
	[switch]$Verify,
	[switch]$Outline
)

Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'

$repoRoot = Split-Path -Parent (Split-Path -Parent $PSScriptRoot)
$netDir = Join-Path $repoRoot 'cb_core/src/net'
$trDir = Join-Path $repoRoot 'cb_core/src/transport'
$netRs = Join-Path $repoRoot 'cb_core/src/net.rs'
$trRs = Join-Path $repoRoot 'cb_core/src/transport.rs'
$portsSrc = Join-Path $netDir 'ports.rs'
$portsDst = Join-Path $trDir 'ports.rs'

# ===========================================================================
# 0. 读取源文件（行数组；拒绝 CRLF，保持 LF 语义）
# ===========================================================================
function Read-LineArray {
	param([string]$Path)
	$text = [System.IO.File]::ReadAllText($Path)
	if ($text.Contains("`r")) {
		throw "源文件含 CRLF，拒绝处理（rustfmt.toml 要求 Unix 换行）: $Path"
	}
	$raw = $text -split "`n"
	$list = [System.Collections.Generic.List[string]]::new()
	foreach ($l in $raw) { $list.Add($l) }
	if ($list.Count -gt 0 -and $list[$list.Count - 1] -eq '') { $list.RemoveAt($list.Count - 1) }
	return , $list.ToArray()
}

function Write-TextLf {
	param([string]$Path, [string]$Text)
	$utf8 = New-Object System.Text.UTF8Encoding($false)
	[System.IO.File]::WriteAllText($Path, $Text, $utf8)
}

# 从 git HEAD 读原始文件（只读，用于源文件已删除后的 -Verify）。
function Get-GitBaselineText {
	param([string]$RepoPath)
	$psi = New-Object System.Diagnostics.ProcessStartInfo
	$psi.FileName = 'git'
	[void]$psi.ArgumentList.Add('-C')
	[void]$psi.ArgumentList.Add($repoRoot)
	[void]$psi.ArgumentList.Add('show')
	[void]$psi.ArgumentList.Add("HEAD:$RepoPath")
	$psi.RedirectStandardOutput = $true
	$psi.RedirectStandardError = $true
	$psi.UseShellExecute = $false
	$psi.StandardOutputEncoding = New-Object System.Text.UTF8Encoding($false)
	$proc = [System.Diagnostics.Process]::Start($psi)
	$text = $proc.StandardOutput.ReadToEnd()
	$err = $proc.StandardError.ReadToEnd()
	$proc.WaitForExit()
	if ($proc.ExitCode -ne 0) {
		throw "git show HEAD:$RepoPath 失败（exit $($proc.ExitCode)）: $err"
	}
	return $text
}

function Get-SourceLines {
	param([string]$Tag)
	$path = if ($Tag -eq 'net') { $netRs } else { $trRs }
	if (Test-Path -LiteralPath $path) {
		return (Read-LineArray $path)
	}
	$repoPath = if ($Tag -eq 'net') { 'cb_core/src/net.rs' } else { 'cb_core/src/transport.rs' }
	$text = Get-GitBaselineText $repoPath
	$raw = $text -split "`n"
	$list = [System.Collections.Generic.List[string]]::new()
	foreach ($l in $raw) { $list.Add($l) }
	if ($list.Count -gt 0 -and $list[$list.Count - 1] -eq '') { $list.RemoveAt($list.Count - 1) }
	return , $list.ToArray()
}

# ===========================================================================
# 1. 源文件块映射
#    每个文件 = Prologue + Sections；Section 的 Ranges 是源文件 1-based 闭区间。
#    Kind:
#      free    —— 顶层项，块之间空一行
#      impl    —— 包一层 `impl NetManager { ... }`（方法体缩进与源文件一致）
#      tests   —— 包一层 `#[cfg(test)] mod tests { <prologue> 空行 块 }`
#      literal —— 块自身已含完整 wrapper（transport 的 tests 就是这种）
# ===========================================================================
$netLimitsTestPrologue = @(
	"`tuse super::{",
	"`t`tcontrol_session_slot_available, default_worker_threads, resolve_max_control_sessions,",
	"`t`tresolve_worker_threads, MAX_CONTROL_SESSIONS_MAX, MAX_INBOUND_CONTROL_SESSIONS,",
	"`t};"
)

$netBroadcastTestPrologue = @(
	"`tuse std::sync::{Arc, Mutex};",
	"`tuse std::time::Duration;",
	'',
	"`tuse tokio::sync::mpsc;",
	'',
	"`tuse super::broadcast_to_online;",
	'',
	"`tuse crate::logs::LogSink;",
	"`tuse crate::session::{SessionCmd, SessionHandle, SessionKind};"
)

$netModPrologue = @(
	'// cb_core/src/net/mod.rs',
	'//',
	'// t27（G4a）机械拆分：本文件只保留 NetManager 聚合结构、模块声明与导出，其余内容',
	'// 原样搬到同目录子模块（零行为变更）。执行体宿主化（唯一所有权 / health / cmd 面）',
	'// 由 G4b（t34）落到 `planes/net`，本任务不做。',
	'//',
	'// `NetManager` 的字段**故意定义在本模块**：Rust 字段私有性以定义模块为界，定义在',
	'// `net` 才能让 `dial`/`maintenance`/`run` 等同级子模块的 `impl NetManager` 直接读写',
	'// 字段，而不必把 16 个字段逐个放宽为 `pub(super)`。',
	'',
	'use std::collections::{HashMap, HashSet};',
	'use std::sync::{Arc, Mutex};',
	'',
	'use tokio::sync::mpsc;',
	'',
	'use crate::discovery::{DiscoveryEvent, DiscoveryService, PeerCandidate};',
	'use crate::logs::LogSink;',
	'use crate::session::SessionHandle;',
	'use crate::store::{Store, StoreReader};',
	'use crate::transport::Transport;',
	'',
	'use data_link::DataPool;',
	'use dial::{BackoffState, DialOutcome};',
	'',
	'mod broadcast;',
	'mod data_link;',
	'mod dial;',
	'mod limits;',
	'mod maintenance;',
	'mod manager;',
	'mod netcmd;',
	'mod run;',
	'',
	'pub use netcmd::NetCmd;'
)

$netLimitsPrologue = @(
	'// cb_core/src/net/limits.rs',
	'//',
	'// t27（G4a）机械拆分：入站会话上限与 net runtime worker 数的常量 / 环境变量解析',
	'// （纯函数，可 socket-free 单测）。原样搬自 `net.rs`（零行为变更）。'
)

$netNetcmdPrologue = @(
	'// cb_core/src/net/netcmd.rs',
	'//',
	'// t27（G4a）机械拆分：NetManager 命令面（§4.4.3 消息即接口；跨执行体只传消息）。',
	'',
	'use tokio::sync::oneshot;',
	'',
	'use crate::api::PeerStatus;'
)

$netDialPrologue = @(
	'// cb_core/src/net/dial.rs',
	'//',
	'// t27（G4a）机械拆分：拨号超时 / 结果、退避状态与拨号结果处理。原样搬自 `net.rs`。',
	'',
	'use std::time::Duration;',
	'',
	'use super::NetManager;',
	'',
	'use crate::discovery::PeerCandidate;',
	'use crate::session::{SessionActor, SessionKind, SessionRole};',
	'use crate::util::now_ms;'
)

$netMaintenancePrologue = @(
	'// cb_core/src/net/maintenance.rs',
	'//',
	'// t27（G4a）机械拆分：发现事件、会话回收 / 退避维护、peer 快照与数据端点轮转。',
	'',
	'use super::data_link::advertised_endpoint_list;',
	'use super::dial::BackoffState;',
	'use super::NetManager;',
	'',
	'use crate::api::{PeerConnectionState, PeerStatus};',
	'use crate::discovery::DiscoveryEvent;',
	'use crate::session::SessionCmd;',
	'use crate::util::now_ms;'
)

$netBroadcastPrologue = @(
	'// cb_core/src/net/broadcast.rs',
	'//',
	'// t27（G4a）机械拆分：广播路径的非阻塞投递与元数据 / 删除广播。',
	'',
	'use tokio::sync::mpsc;',
	'',
	'use super::NetManager;',
	'',
	'use crate::logs::LogSink;',
	'use crate::session::{SessionCmd, SessionHandle};'
)

$netRunPrologue = @(
	'// cb_core/src/net/run.rs',
	'//',
	'// t27（G4a）机械拆分：NetManager 主循环、C1 数据连接建立 / 回退与传输请求投递。',
	'// 原样搬自 `net.rs`（零行为变更）。',
	'',
	'use std::net::IpAddr;',
	'use std::sync::{Arc, Mutex};',
	'use std::time::Duration;',
	'',
	'use tokio::sync::{mpsc, oneshot};',
	'use tokio::time::interval;',
	'',
	'use super::broadcast::try_send_to_session;',
	'use super::data_link::{',
	"`tadvertised_endpoint_list, local_endpoint_for_slot, should_use_data_link, slot_count, DataPool,",
	"`tReserveOutcome,",
	'};',
	'use super::limits::{control_session_slot_available, MAX_INBOUND_DATA_SESSIONS};',
	'use super::NetCmd;',
	'use super::NetManager;',
	'',
	'use crate::logs::LogSink;',
	'use crate::session::{SessionActor, SessionCmd, SessionHandle, SessionKind, SessionRole};',
	'use crate::store::{Store, StoreReader};',
	'use crate::transport::Transport;'
)

$netManagerPrologue = @(
	'// cb_core/src/net/manager.rs',
	'//',
	'// t27（G4a）机械拆分：NetManager 的构造（专用 `cb-net-manager` runtime 线程）与关闭。',
	'// 原样搬自 `net.rs`（零行为变更）。',
	'',
	'use std::collections::{HashMap, HashSet};',
	'use std::sync::{Arc, Mutex};',
	'',
	'use tokio::sync::mpsc;',
	'',
	'use super::data_link::DataPool;',
	'use super::limits::{',
	"`tresolve_max_control_sessions, worker_threads_from_env, MAX_CONTROL_SESSIONS_ENV,",
	"`tMAX_INBOUND_CONTROL_SESSIONS,",
	'};',
	'use super::NetCmd;',
	'use super::NetManager;',
	'',
	'use crate::discovery::DiscoveryService;',
	'use crate::logs::LogSink;',
	'use crate::store::{Store, StoreReader};',
	'use crate::transport::Transport;'
)

$trModPrologue = @(
	'// cb_core/src/transport/mod.rs',
	'//',
	'// t27（G4a）机械拆分：QUIC / rustls 适配层的模块声明与导出面。`Transport` 本体在',
	'// `engine.rs`，QUIC 调参集中在 `tuning.rs`（常量收敛到 `proto/limits.rs` 由后续任务',
	'// 处理）。',
	'',
	'pub mod cert;',
	'mod engine;',
	'pub mod ports;',
	'mod socket;',
	'mod tls;',
	'pub(crate) mod tuning;',
	'',
	'pub use engine::Transport;',
	'pub use quinn::{Connection, RecvStream, SendStream};'
)

$trTlsPrologue = @(
	'// cb_core/src/transport/tls.rs',
	'//',
	'// t27（G4a）机械拆分：rustls 证书验证器（TLS 层不做信任结论，TOFU 在 session 层）。',
	'',
	'use std::fmt::Debug;',
	'use std::sync::Arc;',
	'',
	'use anyhow::Result;',
	'use rustls::client::danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier};',
	'use rustls::crypto::CryptoProvider;',
	'use rustls::crypto::{verify_tls12_signature, verify_tls13_signature};',
	'use rustls::pki_types::{CertificateDer, ServerName, UnixTime};',
	'use rustls::server::danger::{ClientCertVerified, ClientCertVerifier};',
	'use rustls::{DigitallySignedStruct, DistinguishedName, SignatureScheme};'
)

$trTuningPrologue = @(
	'// cb_core/src/transport/tuning.rs',
	'//',
	'// t27（G4a）机械拆分：QUIC 调参常量与 TransportConfig / EndpointConfig 构造。',
	'// 所有数值与实测依据注释逐字保留（零行为变更）。',
	'',
	'use std::time::Duration;',
	'',
	'use quinn::{EndpointConfig, MtuDiscoveryConfig, TransportConfig, VarInt};'
)

$trSocketPrologue = @(
	'// cb_core/src/transport/socket.rs',
	'//',
	'// t27（G4a）机械拆分：UDP socket 绑定与内核收发缓冲设置。',
	'',
	'use std::net::{SocketAddr, UdpSocket};',
	'',
	'use anyhow::{Context, Result};',
	'',
	'use super::tuning::QUIC_SOCKET_BUFFER_BYTES;'
)

$trEnginePrologue = @(
	'// cb_core/src/transport/engine.rs',
	'//',
	'// t27（G4a）机械拆分：Transport 本体（QUIC endpoint 绑定 / 拨号 / 接受 / 关闭）。',
	'// 原样搬自 `transport.rs`（零行为变更）。',
	'',
	'use std::net::{Ipv4Addr, SocketAddr, UdpSocket};',
	'use std::path::Path;',
	'use std::sync::atomic::{AtomicBool, Ordering};',
	'use std::sync::Arc;',
	'',
	'use anyhow::{Context, Result};',
	'use quinn::crypto::rustls::{QuicClientConfig, QuicServerConfig};',
	'use quinn::{Connection, Endpoint, Runtime, ServerConfig, TokioRuntime};',
	'use rustls::{ClientConfig as TlsClientConfig, ServerConfig as TlsServerConfig};',
	'',
	'use super::cert;',
	'use super::ports::{allocate_data_ports, data_endpoint_count_from_env, MAX_PORT_SCAN};',
	'use super::socket::bind_udp_socket;',
	'use super::tls::{BlindVerifier, RequestClientCertVerifier};',
	'use super::tuning::{',
	"`tquic_endpoint_config, quic_transport_config, udp_payload_from_env, QUIC_DEFAULT_UDP_PAYLOAD,",
	"`tQUIC_UDP_PAYLOAD_ENV,",
	'};'
)

# 输出文件规格（顺序 = 写盘顺序）。
$netFileSpecs = [ordered]@{
	'mod.rs' = @{
		Prologue = $netModPrologue
		Sections = @(
			@{ Kind = 'free'; Ranges = @(@{S=82;E=83}, @{S=149;E=195}) }
		)
	}
	'limits.rs' = @{
		Prologue = $netLimitsPrologue
		Sections = @(
			@{ Kind = 'free'; Ranges = @(@{S=35;E=57}, @{S=59;E=80}, @{S=85;E=147}) }
			@{ Kind = 'tests'; Ranges = @(@{S=1633;E=1714}); Prologue = $netLimitsTestPrologue }
		)
	}
	'netcmd.rs' = @{
		Prologue = $netNetcmdPrologue
		Sections = @(
			@{ Kind = 'free'; Ranges = @(@{S=505;E=530}) }
		)
	}
	'dial.rs' = @{
		Prologue = $netDialPrologue
		Sections = @(
			@{ Kind = 'free'; Ranges = @(@{S=197;E=222}, @{S=281;E=285}) }
			@{ Kind = 'impl'; Ranges = @(@{S=1400;E=1484}, @{S=1486;E=1549}) }
		)
	}
	'maintenance.rs' = @{
		Prologue = $netMaintenancePrologue
		Sections = @(
			@{ Kind = 'impl'; Ranges = @(@{S=1103;E=1119}, @{S=1121;E=1194}, @{S=1196;E=1297}, @{S=1299;E=1331}) }
		)
	}
	'broadcast.rs' = @{
		Prologue = $netBroadcastPrologue
		Sections = @(
			@{ Kind = 'free'; Ranges = @(@{S=224;E=279}) }
			@{ Kind = 'impl'; Ranges = @(@{S=1333;E=1382}, @{S=1384;E=1398}) }
			@{ Kind = 'tests'; Ranges = @(@{S=1572;E=1631}); Prologue = $netBroadcastTestPrologue }
		)
	}
	'run.rs' = @{
		Prologue = $netRunPrologue
		Sections = @(
			@{ Kind = 'free'; Ranges = @(@{S=28;E=33}, @{S=287;E=305}, @{S=307;E=322}, @{S=324;E=352}, @{S=354;E=503}) }
			@{ Kind = 'impl'; Ranges = @(@{S=734;E=1101}) }
		)
	}
	'manager.rs' = @{
		Prologue = $netManagerPrologue
		Sections = @(
			@{ Kind = 'impl'; Ranges = @(@{S=533;E=732}, @{S=1551;E=1565}) }
		)
	}
}

$trFileSpecs = [ordered]@{
	'mod.rs' = @{
		Prologue = $trModPrologue
		Sections = @()
	}
	'tls.rs' = @{
		Prologue = $trTlsPrologue
		Sections = @(
			@{ Kind = 'free'; Ranges = @(@{S=30;E=152}) }
		)
	}
	'tuning.rs' = @{
		Prologue = $trTuningPrologue
		Sections = @(
			@{ Kind = 'free'; Ranges = @(@{S=173;E=404}) }
			@{ Kind = 'literal'; Ranges = @(@{S=698;E=890}) }
		)
	}
	'socket.rs' = @{
		Prologue = $trSocketPrologue
		Sections = @(
			@{ Kind = 'free'; Ranges = @(@{S=406;E=450}) }
		)
	}
	'engine.rs' = @{
		Prologue = $trEnginePrologue
		Sections = @(
			@{ Kind = 'free'; Ranges = @(@{S=154;E=171}, @{S=452;E=696}) }
		)
	}
}

# ===========================================================================
# 2. 行内编辑（唯一允许的改动）：跨文件调用的可见性 + 模块路径
#    键 = "<net|transport>:<1-based 行号>"；只允许改这些行，且正则必须命中。
# ===========================================================================
$netEdits = @{
	# ports 下沉后，注释里的模块路径
	'net:127' = @{ Match = '`net::ports`'; New = '`transport::ports`' }
	# dial: DialOutcome / BackoffState 被 mod.rs、run.rs、maintenance.rs 使用
	'net:210' = @{ Match = '^enum DialOutcome'; New = 'pub(super) enum DialOutcome' }
	'net:282' = @{ Match = '^struct BackoffState'; New = 'pub(super) struct BackoffState' }
	'net:283' = @{ Match = '^\tfail_count: u32,'; New = "`tpub(super) fail_count: u32," }
	'net:284' = @{ Match = '^\tnext_retry_ts: i64,'; New = "`tpub(super) next_retry_ts: i64," }
	# limits: 被 run.rs / manager.rs 调用的项
	'net:40' = @{ Match = '^const MAX_INBOUND_DATA_SESSIONS'; New = 'pub(super) const MAX_INBOUND_DATA_SESSIONS' }
	'net:49' = @{ Match = '^const MAX_INBOUND_CONTROL_SESSIONS'; New = 'pub(super) const MAX_INBOUND_CONTROL_SESSIONS' }
	'net:52' = @{ Match = '^const MAX_CONTROL_SESSIONS_ENV'; New = 'pub(super) const MAX_CONTROL_SESSIONS_ENV' }
	'net:63' = @{ Match = '^fn resolve_max_control_sessions'; New = 'pub(super) fn resolve_max_control_sessions' }
	'net:78' = @{ Match = '^fn control_session_slot_available'; New = 'pub(super) fn control_session_slot_available' }
	'net:128' = @{ Match = '^fn worker_threads_from_env'; New = 'pub(super) fn worker_threads_from_env' }
	# broadcast: 被 run.rs / 测试使用
	# 加 `pub(super) ` 后单行超 100 列，直接给出 rustfmt 期望的多行签名（否则 fmt --check 红）
	'net:230' = @{
		Match = '^fn try_send_to_session.*$'
		New = "pub(super) fn try_send_to_session(`n`tsession: &SessionHandle,`n`tcmd: SessionCmd,`n`tlog_sink: &LogSink,`n) -> bool {"
	}
	# broadcast_to_online 只在 broadcast.rs 内部（含同文件测试）使用，保持私有。
	'net:1333' = @{ Match = '^\tfn broadcast_meta'; New = "`tpub(super) fn broadcast_meta" }
	'net:1384' = @{ Match = '^\tfn broadcast_delete'; New = "`tpub(super) fn broadcast_delete" }
	# maintenance: 被 run.rs / dial.rs 调用
	'net:1112' = @{ Match = '^\tfn next_advertised_endpoints'; New = "`tpub(super) fn next_advertised_endpoints" }
	'net:1125' = @{ Match = '^\tasync fn get_peers_info'; New = "`tpub(super) async fn get_peers_info" }
	'net:1196' = @{ Match = '^\tfn maintain_sessions'; New = "`tpub(super) fn maintain_sessions" }
	'net:1299' = @{ Match = '^\tfn handle_discovery_event'; New = "`tpub(super) fn handle_discovery_event" }
	# dial: 被 maintenance.rs / run.rs 调用
	'net:1406' = @{ Match = '^\tfn perform_dial'; New = "`tpub(super) fn perform_dial" }
	'net:1491' = @{ Match = '^\tfn handle_dial_outcome'; New = "`tpub(super) fn handle_dial_outcome" }
	# impl 块跨文件
	'net:734' = @{ Match = '^\tasync fn run\(mut self\)'; New = "`tpub(super) async fn run(mut self)" }
	'net:1551' = @{ Match = '^\tasync fn shutdown\(&self\)'; New = "`tpub(super) async fn shutdown(&self)" }
}

$transportEdits = @{
	# 端口规则下沉到 transport/ports.rs
	'transport:548' = @{ Match = '`crate::net::ports`'; New = '`crate::transport::ports`' }
	'transport:605' = @{ Match = 'crate::net::ports::DATA_ENDPOINT_COUNT_ENV'; New = 'crate::transport::ports::DATA_ENDPOINT_COUNT_ENV' }
	# TLS 验证器被 engine.rs 使用
	'transport:35' = @{ Match = '^struct BlindVerifier'; New = 'pub(super) struct BlindVerifier' }
	'transport:38' = @{ Match = '^\tfn new\(provider'; New = "`tpub(super) fn new(provider" }
	'transport:91' = @{ Match = '^struct RequestClientCertVerifier'; New = 'pub(super) struct RequestClientCertVerifier' }
	'transport:94' = @{ Match = '^\tfn new\(provider'; New = "`tpub(super) fn new(provider" }
	# tuning: engine.rs / socket.rs 需要的常量与构造器
	'transport:218' = @{ Match = '^const QUIC_UDP_PAYLOAD_ENV'; New = 'pub(super) const QUIC_UDP_PAYLOAD_ENV' }
	'transport:226' = @{ Match = '^const QUIC_DEFAULT_UDP_PAYLOAD'; New = 'pub(super) const QUIC_DEFAULT_UDP_PAYLOAD' }
	'transport:250' = @{ Match = '^const QUIC_SOCKET_BUFFER_BYTES'; New = 'pub(super) const QUIC_SOCKET_BUFFER_BYTES' }
	'transport:304' = @{ Match = '^fn quic_transport_config'; New = 'pub(super) fn quic_transport_config' }
	'transport:385' = @{ Match = '^fn udp_payload_from_env'; New = 'pub(super) fn udp_payload_from_env' }
	'transport:398' = @{ Match = '^fn quic_endpoint_config'; New = 'pub(super) fn quic_endpoint_config' }
	# socket: engine.rs 使用
	'transport:417' = @{ Match = '^fn bind_udp_socket'; New = 'pub(super) fn bind_udp_socket' }
	# configure_udp_socket_buffers 只在 socket.rs 内部使用，保持私有。
}

# ===========================================================================
# 3. 校验：覆盖率（无遗漏/无重叠）+ 编辑命中
# ===========================================================================
function Assert-SourceCoverage {
	param([string]$Tag, [string[]]$Lines, [int]$HeaderEnd, $FileSpecs, [hashtable]$Edits)

	$allRanges = New-Object System.Collections.Generic.List[object]
	foreach ($spec in $FileSpecs.Values) {
		foreach ($sec in $spec.Sections) {
			foreach ($r in $sec.Ranges) { $allRanges.Add($r) }
		}
	}

	$covered = @{}
	foreach ($r in $allRanges) {
		if ($r.S -le $HeaderEnd) { throw "${Tag}: 块 $($r.S)-$($r.E) 与头部 $HeaderEnd 重叠" }
		if ($r.E -lt $r.S -or $r.E -gt $Lines.Count) { throw "${Tag}: 块 $($r.S)-$($r.E) 越界（总行数 $($Lines.Count)）" }
		for ($i = $r.S; $i -le $r.E; $i++) {
			if ($covered.ContainsKey($i)) { throw "${Tag}: 行 $i 被多个块覆盖（重叠）" }
			$covered[$i] = $true
		}
	}

	# 头部之后允许丢弃的非空行（它们由脚本重新生成）
	$regenerated = switch ($Tag) {
		'net' { @(532, 1566, 1568, 1569, 1570, 1715) }
		'transport' { @() }
		default { throw "未知 tag: $Tag" }
	}

	$missing = New-Object System.Collections.Generic.List[int]
	for ($i = $HeaderEnd + 1; $i -le $Lines.Count; $i++) {
		if ($Lines[$i - 1].Trim() -eq '') { continue }
		if ($regenerated -contains $i) { continue }
		if (-not $covered.ContainsKey($i)) { $missing.Add($i) }
	}
	if ($missing.Count -gt 0) {
		throw "${Tag}: 这些非空行未被任何块覆盖: $($missing -join ', ')"
	}

	foreach ($key in $Edits.Keys) {
		$lineNo = [int]($key.Split(':')[1])
		if (-not $covered.ContainsKey($lineNo)) { throw "${Tag}: 编辑行 $key 不在任何块内" }
	}

	return [pscustomobject]@{ Tag = $Tag; Covered = $covered.Count; Missing = $missing.Count }
}

function Get-EditedBlock {
	param([string[]]$SourceLines, $Range, [hashtable]$Edits, [string]$Tag)

	$out = New-Object System.Collections.Generic.List[string]
	for ($i = $Range.S; $i -le $Range.E; $i++) {
		$line = $SourceLines[$i - 1]
		$key = "${Tag}:$i"
		if ($Edits.ContainsKey($key)) {
			$edit = $Edits[$key]
			$new = [regex]::Replace($line, $edit.Match, $edit.New)
			if ($new -eq $line) {
				throw "${Tag}:$i 编辑未命中（Match=$($edit.Match)）; 实际行: $line"
			}
			$line = $new
		}
		$out.Add($line)
	}
	while ($out.Count -gt 0 -and $out[0].Trim() -eq '') { $out.RemoveAt(0) }
	while ($out.Count -gt 0 -and $out[$out.Count - 1].Trim() -eq '') { $out.RemoveAt($out.Count - 1) }
	return , $out.ToArray()
}

function Compose-ExpectedText {
	param($Spec, [string[]]$SourceLines, [hashtable]$Edits, [string]$Tag)

	$parts = New-Object System.Collections.Generic.List[string]
	$parts.Add(($Spec.Prologue -join "`n"))

	foreach ($sec in $Spec.Sections) {
		$chunks = New-Object System.Collections.Generic.List[string]
		foreach ($r in $sec.Ranges) {
			$chunks.Add(((Get-EditedBlock -SourceLines $SourceLines -Range $r -Edits $Edits -Tag $Tag) -join "`n"))
		}
		$body = $chunks -join "`n`n"
		switch ($sec.Kind) {
			'free' { $parts.Add($body) }
			'impl' { $parts.Add("impl NetManager {`n" + $body + "`n}") }
			'tests' { $parts.Add("#[cfg(test)]`nmod tests {`n" + ($sec.Prologue -join "`n") + "`n`n" + $body + "`n}") }
			'literal' { $parts.Add($body) }
			default { throw "未知 section kind: $($sec.Kind)" }
		}
	}

	return (($parts -join "`n`n") + "`n")
}

# ===========================================================================
# 4. 主流程
# ===========================================================================
if (-not ($Verify -or $Outline)) {
	if (-not (Test-Path -LiteralPath $netRs)) { throw "找不到 $netRs（可能已拆分；只复核请用 -Verify）" }
	if (-not (Test-Path -LiteralPath $trRs)) { throw "找不到 $trRs（可能已拆分；只复核请用 -Verify）" }
	if (-not (Test-Path -LiteralPath $portsSrc)) { throw "找不到 $portsSrc" }
}

$netLines = Get-SourceLines 'net'
$trLines = Get-SourceLines 'transport'
if ($netLines.Count -ne 1715) { throw "net.rs 行数变了（期望 1715，实际 $($netLines.Count)）；块映射已过期，先复核" }
if ($trLines.Count -ne 890) { throw "transport.rs 行数变了（期望 890，实际 $($trLines.Count)）；块映射已过期，先复核" }

[void](Assert-SourceCoverage -Tag 'net' -Lines $netLines -HeaderEnd 27 -FileSpecs $netFileSpecs -Edits $netEdits)
[void](Assert-SourceCoverage -Tag 'transport' -Lines $trLines -HeaderEnd 29 -FileSpecs $trFileSpecs -Edits $transportEdits)

if ($Outline) {
	Write-Host "[net] net.rs （$($netLines.Count) 行；头 1-27）"
	foreach ($name in $netFileSpecs.Keys) {
		$ranges = $netFileSpecs[$name].Sections | ForEach-Object { $_.Ranges | ForEach-Object { "$($_.S)-$($_.E)" } }
		Write-Host ("  net/{0,-16} <- {1}" -f $name, ($ranges -join ', '))
	}
	Write-Host "[transport] transport.rs （$($trLines.Count) 行；头 1-29）"
	foreach ($name in $trFileSpecs.Keys) {
		$ranges = $trFileSpecs[$name].Sections | ForEach-Object { $_.Ranges | ForEach-Object { "$($_.S)-$($_.E)" } }
		Write-Host ("  transport/{0,-10} <- {1}" -f $name, ($ranges -join ', '))
	}
	Write-Host "覆盖校验通过；编辑 net=$($netEdits.Count) transport=$($transportEdits.Count)"
	return
}

$expected = [ordered]@{}
foreach ($name in $netFileSpecs.Keys) {
	$expected["$netDir/$name"] = Compose-ExpectedText -Spec $netFileSpecs[$name] -SourceLines $netLines -Edits $netEdits -Tag 'net'
}
foreach ($name in $trFileSpecs.Keys) {
	$expected["$trDir/$name"] = Compose-ExpectedText -Spec $trFileSpecs[$name] -SourceLines $trLines -Edits $transportEdits -Tag 'transport'
}
# ports 下沉：逐字节复制
$portsText = if (Test-Path -LiteralPath $portsSrc) {
	[System.IO.File]::ReadAllText($portsSrc)
} else {
	Get-GitBaselineText 'cb_core/src/net/ports.rs'
}
$expected[$portsDst] = $portsText

if ($Verify) {
	$bad = New-Object System.Collections.Generic.List[string]
	foreach ($path in $expected.Keys) {
		if (-not (Test-Path -LiteralPath $path)) { $bad.Add("缺少文件: $path"); continue }
		$actual = [System.IO.File]::ReadAllText($path)
		if ($actual -ne $expected[$path]) {
			$bad.Add("内容不一致: $path")
			$exp = $expected[$path] -split "`n"
			$act = $actual -split "`n"
			for ($i = 0; $i -lt [Math]::Min($exp.Count, $act.Count); $i++) {
				if ($exp[$i] -ne $act[$i]) {
					$bad.Add(("  首个差异 @ 行 {0}: 期望<{1}> 实际<{2}>" -f ($i + 1), $exp[$i], $act[$i]))
					break
				}
			}
		}
	}
	foreach ($stale in @($netRs, $trRs, $portsSrc)) {
		if (Test-Path -LiteralPath $stale) { $bad.Add("旧文件仍存在: $stale") }
	}
	if ($bad.Count -gt 0) {
		Write-Host '复核失败：'
		$bad | ForEach-Object { Write-Host "  $_" }
		throw 'split-net-transport -Verify 失败'
	}
	Write-Host '复核通过：net/ 8 文件、transport/ 6 文件、ports 下沉，均与块映射逐字节一致。'
	return
}

# 写盘（记录已创建的文件，失败时回滚）
$created = New-Object System.Collections.Generic.List[string]
try {
	foreach ($path in $expected.Keys) {
		if (-not (Test-Path -LiteralPath $path)) { $created.Add($path) }
		Write-TextLf -Path $path -Text $expected[$path]
	}

	foreach ($path in $expected.Keys) {
		$actual = [System.IO.File]::ReadAllText($path)
		if ($actual -ne $expected[$path]) { throw "写盘后复核不一致: $path" }
	}

	[System.IO.File]::Delete($netRs)
	[System.IO.File]::Delete($trRs)
	[System.IO.File]::Delete($portsSrc)

	Write-Host '生成完成：'
	Write-Host ("  cb_core/src/net/        {0} 个文件" -f $netFileSpecs.Count)
	Write-Host ("  cb_core/src/transport/  {0} 个文件（含下沉的 ports.rs）" -f ($trFileSpecs.Count + 1))
	Write-Host '  net.rs / transport.rs / net/ports.rs 已删除'
}
catch {
	foreach ($path in $created) {
		if (Test-Path -LiteralPath $path) { [System.IO.File]::Delete($path) }
	}
	if (-not (Test-Path -LiteralPath $netRs)) { Write-TextLf -Path $netRs -Text (($netLines -join "`n") + "`n") }
	if (-not (Test-Path -LiteralPath $trRs)) { Write-TextLf -Path $trRs -Text (($trLines -join "`n") + "`n") }
	if (-not (Test-Path -LiteralPath $portsSrc)) { Write-TextLf -Path $portsSrc -Text $portsText }
	throw
}
