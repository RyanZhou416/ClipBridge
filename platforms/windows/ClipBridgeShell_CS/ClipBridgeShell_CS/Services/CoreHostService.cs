using System;
using System.Collections.Generic;
using System.Linq;
using System.Runtime.InteropServices;
using System.Text;
using System.Text.Json;
using System.Text.Json.Serialization;
using System.Threading;
using System.Threading.Tasks;
using ClipBridgeShell_CS.Contracts.Services;
using ClipBridgeShell_CS.Core.Models;
using ClipBridgeShell_CS.Core.Services;
using ClipBridgeShell_CS.Helpers;
using ClipBridgeShell_CS.Interop;
using ClipBridgeShell_CS.Models;
using ClipBridgeShell_CS.Stores;
using Microsoft.Extensions.Logging;
using Windows.Storage;
using WinUI3Localizer;

namespace ClipBridgeShell_CS.Services;

public sealed class CoreHostService : ICoreHostService
{
    // 壳侧期望的 FFI ABI 主版本：必须与 Rust 导出 cb_get_ffi_version 返回的 major 一致。
    // 依据：crates/cb_core_ffi/src/exports.rs 中 cb_get_ffi_version 返回 1，macOS 壳同样期望 1。
    private const uint ExpectedFfiAbiMajor = 1;

    /// <summary>
    /// 账号已配置但凭据不可读时展示给用户的降级提示（审计 F11）。
    /// </summary>
    private const string CredentialsUnavailableMessage = "无法读取账户凭据，请重新登录/重新设置密码";

    private readonly CoreConfigBuilder _cfgBuilder = new();
    private readonly IDataRootProvider _dataRootProvider;
    private readonly ICoreLibraryLocator _coreLibraryLocator;
    private readonly uint _expectedFfiAbiMajor;
    private CoreInterop.CbOnEventFn? _onEventThunk;
    private GCHandle _selfHandle;
    // 世代句柄（核心文档 4.8.4）：u64 索引，不是指针。0 表示无效/已关停，
    // 外壳只做透传，绝不解引用、不持久化。
    private ulong _coreHandle;
    // 保护 _coreHandle 的“取句柄 → 调用 FFI”与 ShutdownAsync 的“清空 → cb_shutdown”互斥。
    private readonly object _handleLock = new();
    // 串行化 Initialize/Shutdown/InitializeWithAccount。只使用 WaitAsync：
    // UI 线程等待生命周期锁时绝不能阻塞消息循环。
    private readonly SemaphoreSlim _lifecycleGate = new(1, 1);
    // 捕获触发初始化的调用方（生产路径 = UI）的 SynchronizationContext。
    // 初始化体已经整体移到线程池，StateChanged 必须回到该上下文，
    // 否则订阅者在线程池上创建 DispatcherTimer/改绑定属性会违反 WinUI 线程亲和性。
    private SynchronizationContext? _stateChangedContext;
    private readonly EventPumpService _eventPump;
    private readonly ILocalSettingsService _localSettingsService;
    private readonly IAccountService? _accountService;
    private readonly ILogger<CoreHostService>? _logger;
    // 定义 JSON 序列化选项
    private readonly JsonSerializerOptions _jsonOpts;
    // 解析 Core 返回的 envelope 时复用同一组选项（与旧 CoreInterop 内部行为保持一致）
    private static readonly JsonSerializerOptions _parseOpts = new()
    {
        PropertyNameCaseInsensitive = true,
        NumberHandling = JsonNumberHandling.AllowReadingFromString
    };
    // 保存当前账号 UID，用于检测账号切换
    private string? _currentAccountUid;

    // 设备策略写入必须严格按用户触发顺序执行：
    // 每次调用都排进同一个 Core 级串行任务尾，而不是由某个页面自己起消费者。
    // 这样跨页面/跨 ViewModel 的快速切换也不会出现“旧写入后完成、覆盖新状态”。
    private readonly SerializedTaskTail _policyWrites = new();

    // 尚未被核心确认的策略意图（per-Core，跨页面共享），用于刷新时覆盖旧快照。
    private readonly PeerPolicyIntentRegistry _policyIntents = new();
    private readonly object _policyIntentGate = new();

    // Core 生命周期代号：每次 shutdown/initialize 都递增。排队的设备写携带入队时的代号，
    // 一旦核心已经关停并用新账号重新初始化，旧写就不能再落到新账号的 store 上。
    private long _coreLifecycleEpoch;

    // 设备页快照的“年龄”信号：入队、结算、生命周期切换都会递增。
    // DevicesViewModel 在 ListPeers 之前捕获、在应用旧快照之前复核。
    private long _peerPolicyMutationVersion;

    /// <summary>
    /// 仅供测试宿主使用：置 true 后传给 core 的 config 会带 disable_network=true，
    /// core 不启动 NetManager（不 bind 端口、不起 mDNS），避免 Windows 防火墙弹窗。
    /// 生产路径必须保持 false。
    /// </summary>
    public static bool DisableNetwork
    {
        get; set;
    }

    public CoreState State { get; private set; } = CoreState.NotLoaded;
    public CoreDiagnostics Diagnostics { get; } = new();
    public event Action<CoreState>? StateChanged;
    public string? LastError
    {
        get; private set;
    }

    public CoreHostService(
        EventPumpService eventPump,
        ILocalSettingsService localSettingsService,
        ILoggerFactory? loggerFactory = null,
        IAccountService? accountService = null,
        IDataRootProvider? dataRootProvider = null)
        : this(
            eventPump,
            localSettingsService,
            loggerFactory,
            accountService,
            dataRootProvider ?? new DefaultDataRootProvider(),
            new DefaultCoreLibraryLocator(),
            ExpectedFfiAbiMajor)
    {
    }

    /// <summary>
    /// 测试/宿主专用构造：显式注入数据根、原生库定位器与期望 ABI 主版本。
    /// 生产公开构造固定使用 <see cref="DefaultDataRootProvider"/>、真实 DLL 搜索和
    /// <see cref="ExpectedFfiAbiMajor"/>，行为与历史实现一致。
    /// </summary>
    internal CoreHostService(
        EventPumpService eventPump,
        ILocalSettingsService localSettingsService,
        ILoggerFactory? loggerFactory,
        IAccountService? accountService,
        IDataRootProvider dataRootProvider,
        ICoreLibraryLocator coreLibraryLocator,
        uint expectedFfiAbiMajor)
    {
        _eventPump = eventPump;
        _localSettingsService = localSettingsService;
        _accountService = accountService;
        _dataRootProvider = dataRootProvider ?? throw new ArgumentNullException(nameof(dataRootProvider));
        _coreLibraryLocator = coreLibraryLocator ?? throw new ArgumentNullException(nameof(coreLibraryLocator));
        _expectedFfiAbiMajor = expectedFfiAbiMajor;
        _logger = loggerFactory?.CreateLogger<CoreHostService>();
        _jsonOpts = new JsonSerializerOptions
        {
            PropertyNamingPolicy = JsonNamingPolicy.SnakeCaseLower,
            WriteIndented = false,
            DefaultIgnoreCondition = System.Text.Json.Serialization.JsonIgnoreCondition.WhenWritingNull
        };
    }

    /// <summary>
    /// 启动核心。等待生命周期锁与全部初始化工作都不在 UI 线程上同步执行：
    /// UI 线程只做状态位更新与事件投递，目录探测/建库/DLL/ABI/FFI 全在线程池。
    /// </summary>
    public async Task InitializeAsync(CancellationToken ct = default)
    {
        CaptureStateChangedContext();
        await _lifecycleGate.WaitAsync(ct).ConfigureAwait(true);
        try
        {
            await InitializeCoreAsync(ct).ConfigureAwait(true);
        }
        finally
        {
            _lifecycleGate.Release();
        }
    }

    /// <summary>
    /// 初始化核心（调用方必须已持有 <see cref="_lifecycleGate"/>）。
    /// 状态位在调用方上下文立即更新；实际初始化体通过 Task.Run 下沉到线程池。
    /// </summary>
    private async Task InitializeCoreAsync(CancellationToken ct)
    {
        if (State is CoreState.Loading or CoreState.Ready) return;

        // 新生命周期开始：让仍排在策略任务尾里的旧设备写失效，并清掉旧账号的未结算意图。
        BeginNewCoreLifecycle();

        LastError = null;
        SetState(CoreState.Loading);

        try
        {
            await Task.Run(() => InitializeCoreBodyAsync(ct), ct).ConfigureAwait(true);
        }
        catch (OperationCanceledException)
        {
            // 取消只作用于“尚未开始执行”的初始化；已经进入 FFI 的调用会自然完成。
            SetState(CoreState.NotLoaded);
            throw;
        }
        catch (Exception ex)
        {
            // 初始化体本身已对可预期失败做了 Degraded 归类；这里兜住账号/存储等
            // 在旧的 UI 线程续体上可能逸出的异常，避免 State 永远停在 Loading。
            Diagnostics.LastInitSummary = $"Init failed: {ex.GetType().Name}: {ex.Message}";
            LastError = ex.Message;
            SetState(CoreState.Degraded);
        }
    }

    /// <summary>
    /// 初始化体：只允许在线程池线程执行。包含目录创建、便携路径探测、DLL/ABI 检查、
    /// cb_init 以及初始化后的日志写入，因此即使一次初始化很慢也不会冻结 UI。
    /// </summary>
    private async Task InitializeCoreBodyAsync(CancellationToken ct)
    {
        ct.ThrowIfCancellationRequested();
        _logger?.LogInformation("CoreHostService initializing...");

        // 账号凭据必须在初始化核心之前可用：core 用 account_password 注册 OPAQUE 账号，
        // 空密码 = 任何 LAN peer 都能通过握手并被自动 TOFU 固定（审计 F11，fail-closed）。
        string accountUid;
        string accountPassword;

        if (_accountService == null)
        {
            // 生产 DI 始终注入 IAccountService；缺失时无法证明凭据可用，绝不能回退到空密码。
            FailClosedForCredentials("IAccountService is not available.");
            return;
        }

        var accountState = await _accountService.LoadAccountStateAsync();

        if (!accountState.Configured)
        {
            // 用户名和密码都不存在 = 合法的首次运行：保持原有“等待登录”行为。
            _logger?.LogInformation("No account configured, waiting for account login");
            LastError = "需要登录账号";
            SetState(CoreState.NotLoaded);
            return;
        }

        if (!accountState.PasswordAvailable
            || string.IsNullOrWhiteSpace(accountState.Username)
            || string.IsNullOrWhiteSpace(accountState.Password))
        {
            // 账号存在但密码不可读（PasswordVault 被清空/迁移失败/Windows Hello 失败）。
            FailClosedForCredentials("Account is configured but its password is unavailable.");
            return;
        }

        accountUid = accountState.Username;
        accountPassword = accountState.Password;

        var deviceId = await GetOrCreateDeviceIdAsync();

        // 1. 路径构建（唯一解析入口：生产为 CoreConfigBuilder，测试注入临时根）
        var dataRoot = _dataRootProvider.Current;
        var paths = _cfgBuilder.BuildPaths(dataRoot);
        Diagnostics.AppDataDir = paths.AppDataDir;
        Diagnostics.CoreDataDir = paths.CoreDataDir;
        Diagnostics.CacheDir = paths.CacheDir;
        Diagnostics.LogDir = paths.LogDir;

        // 便携模式被请求但 <exeDir>\data 不可写时，解析器已经整体回退到 %LOCALAPPDATA%
        // （不会一半写便携目录、一半写 LocalAppData）。这里必须留下日志；App 启动时还会
        // 弹一次明确的用户提示（见 App.NotifyPortableDataRootFallback）。
        if (dataRoot.PortableFallbackReason is { Length: > 0 } fallbackReason)
        {
            _logger?.LogWarning(
                "Portable data root is not usable; falling back to {Fallback}. Reason: {Reason}",
                dataRoot.Root,
                fallbackReason);
        }
        else if (dataRoot.IsPortable)
        {
            _logger?.LogInformation("Portable data root in use: {Root}", dataRoot.Root);
        }

        // 不再在这里重复拼路径：统一用 BuildPaths 的结果，避免出现“诊断显示的路径”
        // 与“真正传给 core 的路径”不一致（历史 bug 的来源之一）。
        // 唯一解析入口：`ResolveCoreDataDirs`（`cb_init` 与 `cb_restore_backup` 共用，
        // 两者必须拿到**同一对**目录，否则恢复会换掉一个 Core 根本不用的目录）。
        var (localFolder, cacheFolder) = ResolveCoreDataDirs(paths);

        if (!RuntimeHelper.IsMSIX)
        {
            // 一次性清理旧布局留下的空目录（core/、logs/、shell/）。
            TryRemoveEmptyLegacyDirs(paths.AppDataDir);
        }

        // 更新当前账号 UID（用于后续检测账号切换）
        _currentAccountUid = accountUid;

        // 防御性兜底：上面的分支已保证密码非空；这里再守一次 FFI 边界的不变量，
        // 任何未来的改动都不得让空密码进入 core。
        if (string.IsNullOrWhiteSpace(accountPassword))
        {
            FailClosedForCredentials("Account password became empty before core init.");
            return;
        }

        var config = new
        {
            device_id = deviceId, // 手动写成 snake_case 属性名，或者依赖 Policy
            device_name = System.Environment.MachineName,
            account_uid = accountUid,
            account_password = accountPassword,
            data_dir = localFolder,
            cache_dir = cacheFolder,

            // 测试宿主可关闭核心网络栈，避免 bind/mDNS 触发 Windows 防火墙弹窗。
            // 生产路径 DisableNetwork 恒为 false。
            disable_network = DisableNetwork,

            // 嵌套的 app_config
            app_config = new
            {
                global_policy = "AllowAll",
                size_limits = new
                {
                    soft_text_bytes = 1024 * 1024
                }
            }
        };

        var configJson = JsonSerializer.Serialize(config, _jsonOpts);

        // 2. 查找 DLL
        var dllFullPath = _coreLibraryLocator.FindCoreLibrary();
        Diagnostics.DllPath = dllFullPath;

        if (string.IsNullOrWhiteSpace(dllFullPath) || !File.Exists(dllFullPath))
        {
            _logger?.LogWarning("Core DLL not found");
            Diagnostics.DllLoadError = "DLL not found in app output directories.";
            Diagnostics.LastInitSummary = "Core degraded: DLL missing.";
            LastError = Diagnostics.DllLoadError;
            SetState(CoreState.Degraded);
            return;
        }
        _logger?.LogInformation("Core DLL loaded from: {Path}", dllFullPath);

        try
        {
            // 3. 检查 ABI：显式加载目标 DLL 读取版本，错误能在 ConfigureDllPath 之前
            //    被归类为 DllNotFound / BadImageFormat / EntryPointNotFound，不会被
            //    进程内已解析的另一个模块句柄掩盖（测试负路径依赖这个顺序）。
            var (major, minor) = CoreNativeLibrary.ProbeFfiVersion(dllFullPath);
            Diagnostics.FfiAbiMajor = major;
            Diagnostics.FfiAbiMinor = minor;

            // ABI 主版本不匹配是硬失败：继续初始化会在不兼容的 ABI 上调用 FFI，只会静默错乱。
            // 与 init 失败保持一致的对外表现：State=Degraded、LastError、LastInitSummary 都会被设置。
            if (major != _expectedFfiAbiMajor)
            {
                _logger?.LogError(
                    "FFI ABI mismatch: core reports {CoreMajor}.{CoreMinor}, shell requires major {ExpectedMajor}",
                    major, minor, _expectedFfiAbiMajor);
                LastError = $"FFI ABI 不兼容：core 返回 {major}.{minor}，壳侧要求 major {_expectedFfiAbiMajor}。";
                Diagnostics.LastInitSummary = $"Core degraded: FFI ABI mismatch (core {major}.{minor}, shell {_expectedFfiAbiMajor}.x).";
                SetState(CoreState.Degraded);
                return;
            }

            // 4. 配置 Resolver（CoreInterop 内部线程安全且幂等）。如果进程已经指向另一个 DLL，
            //    继续初始化会让 ABI 探测（B）与实际 FFI 调用（A）使用不同库；必须 fail-closed，
            //    不能让“验证 B 实际用 A”。
            if (!CoreInterop.ConfigureDllPath(dllFullPath))
            {
                _logger?.LogError(
                    "Refusing to initialize core: FFI resolver already points to a different DLL than {RequestedPath}",
                    dllFullPath);
                Diagnostics.DllLoadError = "ResolverConflict: FFI resolver is already bound to a different core DLL in this process.";
                Diagnostics.LastInitSummary = "Core degraded: conflicting core DLL path already configured.";
                LastError = "FFI 解析器已绑定到另一个 core DLL，拒绝在同一进程内混用不同实现。";
                SetState(CoreState.Degraded);
                return;
            }

            // 5. 准备回调
            _onEventThunk = (eventJsonPtr, userData) =>
            {
                var json = Marshal.PtrToStringUTF8(eventJsonPtr) ?? "{}";
                _eventPump.Enqueue(json);
            };
            if (!_selfHandle.IsAllocated) _selfHandle = GCHandle.Alloc(this);
            var userData = GCHandle.ToIntPtr(_selfHandle);

            // 6. Init
            // 记录初始化开始时间，用于写入"核心开"日志（使其时间戳早于核心初始化日志）
            // 注意：核心初始化日志是在 cb_init 调用时立即写入的，所以我们需要使用一个更早的时间戳
            var initStartTime = DateTimeOffset.UtcNow.ToUnixTimeMilliseconds() - 50; // 减去50ms，确保早于核心初始化日志

            // [FIX] 必须使用 Task.Run 避免阻塞 UI 线程，虽然 init 应该很快
            var initData = await Task.Run(() =>
            {
                var envelopePtr = CoreInterop.cb_init(configJson, _onEventThunk, userData);
                var envelopeJson = CoreInterop.PtrToStringAndFree(envelopePtr);
                Diagnostics.LastInitEnvelopeJson = envelopeJson;

                // 成功信封（核心文档 4.8.7）：
                //   {"ok":true,"data":{"handle":"<u64 十进制字符串>","instance_id":"uuid","event_seq":0}}
                // handle 是世代索引，不是指针：按无符号 64 位解析，绝不解引用。
                if (!TryParseEnvelope<CoreInitData>(envelopeJson, out var parsed, out var errCode, out var errMsg)
                    || parsed is null)
                {
                    throw new Exception($"Core error: {errCode} - {errMsg}");
                }

                if (parsed.Handle == 0)
                {
                    throw new Exception("Init OK but returned an invalid core handle (0).");
                }

                return parsed;
            });

            // 句柄的写入也必须与 ShutdownAsync 的读取/清空互斥。
            lock (_handleLock)
            {
                _coreHandle = initData.Handle;
            }

            // instance_id 是“这一次 Core 实例”的标识（4.8.1）：持久化上一次的值，
            // 变化即丢弃全部本地投影（由事件泵统一清空 History/Peer/Transfer/ingest 账本）。
            await ApplyCoreInstanceAsync(initData).ConfigureAwait(true);

            _logger?.LogInformation(
                "Core initialized successfully, handle: {Handle}, instance_id: {InstanceId}, event_seq: {EventSeq}",
                _coreHandle,
                initData.InstanceId ?? "(none)",
                initData.EventSeq);
            Diagnostics.LastInitSummary = "Init OK";
            SetState(CoreState.Ready);
            StartupTrace.Mark("core-ready");

            // 写入"核心开"日志到核心（使用较早的时间戳，使其出现在核心初始化日志之前）。
            // 通过 TryUseHandle 走句柄锁：State=Ready 之后策略写入/日志查询可能已经并发进入，
            // 不能绕过锁直接读 _coreHandle 调 FFI。
            try
            {
                var messageEn = "-------------Core Started-----------";
                var messageZhCn = "-------------核心开-----------";
                TryUseHandle(h =>
                {
                    WriteLogCore(h, 2, "System", "Separator", messageEn, messageZhCn, null, null, initStartTime);
                    return true;
                });
            }
            catch (Exception ex)
            {
                System.Diagnostics.Debug.WriteLine($"[CoreHostService] Failed to write 'Core Started' log: {ex}");
            }
        }
        catch (DllNotFoundException ex)
        {
            _logger?.LogError(ex, "Core initialization failed");
            Diagnostics.DllLoadError = $"DllNotFound: {ex.Message}";
            Diagnostics.LastInitSummary = "Core degraded: DLL load failed.";
            LastError = ex.Message;
            SetState(CoreState.Degraded);
        }
        catch (BadImageFormatException ex)
        {
            _logger?.LogError(ex, "Core initialization failed");
            Diagnostics.DllLoadError = $"BadImageFormat: {ex.Message}";
            Diagnostics.LastInitSummary = "Core degraded: Arch mismatch (x64/x86).";
            LastError = ex.Message;
            SetState(CoreState.Degraded);
        }
        catch (EntryPointNotFoundException ex)
        {
            _logger?.LogError(ex, "Core initialization failed");
            Diagnostics.DllLoadError = $"EntryPointNotFound: {ex.Message}";
            Diagnostics.LastInitSummary = "Core degraded: incompatible core library (missing FFI export).";
            LastError = ex.Message;
            SetState(CoreState.Degraded);
        }
        catch (Exception ex)
        {
            Diagnostics.LastInitSummary = $"Init failed: {ex.GetType().Name}: {ex.Message}";
            LastError = ex.Message;
            SetState(CoreState.Degraded);
        }
    }

    /// <summary>
    /// 在账号登录后初始化核心
    /// </summary>
    public async Task InitializeWithAccountAsync(CancellationToken ct = default)
    {
        CaptureStateChangedContext();
        await _lifecycleGate.WaitAsync(ct).ConfigureAwait(true);
        try
        {
            // 凭据读取可能是同步 PasswordVault/DPAPI 调用；放到线程池，避免登录后的
            // 首次初始化又回到 UI 线程上做同步 I/O。
            string? newAccountUid = null;
            var accountService = _accountService;
            if (accountService != null)
            {
                var accountState = await Task.Run(() => accountService.LoadAccountStateAsync(), ct)
                    .ConfigureAwait(true);
                if (accountState.Configured && accountState.PasswordAvailable)
                {
                    newAccountUid = accountState.Username;
                }
            }

            // 检测账号是否改变
            var accountChanged = _currentAccountUid != null && newAccountUid != null && _currentAccountUid != newAccountUid;

            // 如果已经初始化，先关闭（复用持有锁的内部实现，避免重入死锁）。
            if (State == CoreState.Ready || State == CoreState.Loading)
            {
                await ShutdownCoreAsync(ct).ConfigureAwait(true);
            }

            // 如果账号改变了，清理证书文件（在初始化前）
            if (accountChanged)
            {
                _logger?.LogInformation("Account changed from {OldUid} to {NewUid}, clearing certificate", _currentAccountUid, newAccountUid);
                await ClearCertificateFilesAsync().ConfigureAwait(true);
            }

            // 重新初始化
            await InitializeCoreAsync(ct).ConfigureAwait(true);

            // 更新当前账号 UID
            _currentAccountUid = newAccountUid;
        }
        finally
        {
            _lifecycleGate.Release();
        }
    }

    /// <summary>
    /// 直接清理证书文件（不依赖核心实例）。路径解析（便携探测）与删除都在线程池执行。
    /// </summary>
    private Task ClearCertificateFilesAsync()
    {
        return Task.Run(() =>
        {
            try
            {
                string localFolder;
                if (RuntimeHelper.IsMSIX)
                {
                    localFolder = ApplicationData.Current.LocalFolder.Path;
                }
                else
                {
                    // 与 CoreHostService.InitializeAsync 使用同一个注入根：便携/默认/测试
                    // 三个来源下证书都留在本次运行真正使用的数据根内。
                    localFolder = _dataRootProvider.Current.Root;
                }

                var tlsDir = System.IO.Path.Combine(localFolder, "tls");

                if (System.IO.Directory.Exists(tlsDir))
                {
                    try
                    {
                        System.IO.Directory.Delete(tlsDir, true);
                        _logger?.LogInformation("Certificate directory cleared: {Path}", tlsDir);
                    }
                    catch (Exception ex)
                    {
                        _logger?.LogWarning(ex, "Failed to clear certificate directory: {Path}", tlsDir);
                    }
                }
            }
            catch (Exception ex)
            {
                _logger?.LogWarning(ex, "Failed to clear certificate files");
            }
        });
    }

    public async Task ShutdownAsync(CancellationToken ct = default)
    {
        CaptureStateChangedContext();
        await _lifecycleGate.WaitAsync(ct).ConfigureAwait(true);
        try
        {
            await ShutdownCoreAsync(ct).ConfigureAwait(true);
        }
        finally
        {
            _lifecycleGate.Release();
        }
    }

    /// <summary>
    /// 关闭核心（调用方必须已持有 <see cref="_lifecycleGate"/>）。
    /// </summary>
    private async Task ShutdownCoreAsync(CancellationToken ct)
    {
        if (State == CoreState.NotLoaded)
        {
            return;
        }

        // 先换生命周期代号：随后才进入 ShuttingDown/重新 Init，任何尚未执行的旧设备写
        // 都必须在触碰新 handle 之前被拒绝。
        BeginNewCoreLifecycle();

        SetState(CoreState.ShuttingDown);

        // 清空句柄与 cb_shutdown 必须在 _handleLock 内完成：
        // 并发的 Core 调用要么在锁前拿到有效句柄并完成调用，要么在锁后看到 0，
        // 不会在 Core 释放槽位之后继续使用已经失效的世代句柄。
        await Task.Run(() =>
        {
            lock (_handleLock)
            {
                var handle = _coreHandle;
                _coreHandle = 0;

                if (handle == 0)
                {
                    // 幂等：第二次 Shutdown（或从未初始化）不调用 FFI、不抛异常，直接成功返回。
                    return;
                }

                // 写入"核心关"日志到核心（在关闭前）
                try
                {
                    var messageEn = "-------------Core Stopped-----------";
                    var messageZhCn = "-------------核心关-----------";
                    WriteLogCore(handle, 2, "System", "Separator", messageEn, messageZhCn, null, null, 0);
                }
                catch (Exception ex)
                {
                    System.Diagnostics.Debug.WriteLine($"[CoreHostService] Failed to write 'Core Stopped' log: {ex}");
                }

                try
                {
                    // cb_shutdown 返回 *const c_char envelope：成功/失败都要按 ok 解析并释放，
                    // 否则每次关停泄漏一个 Core 分配，且错误无法诊断（核心文档 4.8.7）。
                    var shutdownPtr = CoreInterop.cb_shutdown(handle);
                    var shutdownJson = CoreInterop.PtrToStringAndFree(shutdownPtr);

                    if (TryParseEnvelope<JsonElement>(shutdownJson, out _, out var errCode, out var errMsg))
                    {
                        _logger?.LogInformation("Core shutdown completed (ok=true).");
                    }
                    else
                    {
                        // Core 已判定关停失败也不能抛：ShutdownAsync 的契约是“幂等且不抛”。
                        _logger?.LogWarning(
                            "Core shutdown returned ok=false: {Code} - {Message}",
                            errCode ?? CoreErrorCodes.Unknown,
                            errMsg);
                    }
                }
                catch (Exception ex)
                {
                    System.Diagnostics.Debug.WriteLine($"[CoreHostService] ShutdownAsync: Shutdown error: {ex}");
                }
            }
        });

        // 句柄已失效：之后到达的事件不得再落到本地投影。
        _eventPump.ClearCoreInstance();

        if (_selfHandle.IsAllocated)
        {
            _selfHandle.Free();
        }

        SetState(CoreState.NotLoaded);
    }

    /// <summary>
    /// 在句柄锁内执行 <paramref name="action"/>，保证执行期间不会发生 <see cref="ShutdownAsync"/> 的释放逻辑。
    /// 只供本类内部的强类型 Core Bridge 方法与集成测试使用；不从 <see cref="ICoreHostService"/> 暴露裸句柄，
    /// 避免 UI 层再次绕过 Core Bridge 并引入 TOCTOU。
    /// </summary>
    /// <param name="action">接收当前核心句柄的委托；返回 true 表示调用成功。</param>
    /// <returns>句柄可用时返回 <paramref name="action"/> 的结果；句柄不可用时返回 false。</returns>
    internal bool TryUseHandle(Func<ulong, bool> action)
    {
        return TryUseHandleCore(null, null, action);
    }

    /// <summary>
    /// 设备写专用：在拿到句柄锁之后再校验生命周期代号。
    /// 这样即使调用方在等锁期间核心已经被 shutdown+init 到新账号，也不会把旧操作写到新 handle。
    /// </summary>
    private bool TryUseHandleForLifecycle(long expectedEpoch, string operation, Func<ulong, bool> action)
    {
        return TryUseHandleCore(expectedEpoch, operation, action);
    }

    private bool TryUseHandleCore(long? expectedEpoch, string? operation, Func<ulong, bool> action)
    {
        if (action is null)
        {
            throw new ArgumentNullException(nameof(action));
        }

        lock (_handleLock)
        {
            if (expectedEpoch.HasValue)
            {
                ThrowIfCoreLifecycleChanged(expectedEpoch.Value, operation ?? "Core operation");
            }

            var handle = _coreHandle;
            if (State != CoreState.Ready || handle == 0)
            {
                return false;
            }

            // 帧时序诊断（默认关闭）：所有 cb_* 调用都经过这里，因此在这里统一计时即可覆盖
            // “UI 线程上同步调用 FFI”的情况（超过 5ms 才落盘，标签取调用方方法名）。
            // 未设置 CB_FRAME_TRACE 时 FrameTrace.Enabled 为 false，下面多出的只有一次字段读取。
            if (!FrameTrace.Enabled)
            {
                return action(handle);
            }

            var ffiStart = FrameTrace.BeginFfiCall();
            try
            {
                return action(handle);
            }
            finally
            {
                FrameTrace.EndFfiCall(ffiStart);
            }
        }
    }

    /// <summary>
    /// 账号已配置但凭据不可用时的 fail-closed 出口：不初始化核心/NetManager，
    /// 进入 UI 可展示的 Degraded 状态，并把可操作的原因写入 LastError。
    /// </summary>
    private void FailClosedForCredentials(string logReason)
    {
        _logger?.LogWarning("Refusing to initialize core: {Reason}", logReason);
        LastError = CredentialsUnavailableMessage;
        Diagnostics.LastInitSummary = "Core degraded: account credentials unavailable.";
        SetState(CoreState.Degraded);
    }

    /// <summary>
    /// 一次性清理旧布局遗留的空目录（`%LOCALAPPDATA%\ClipBridge\{core,logs,shell}`）。
    ///
    /// 这些目录是历史 `BuildPaths` 创建的，但运行中的 core 从未使用（data_dir 一直是
    /// LocalAppData\ClipBridge 根目录）。只删除**完全为空**的目录；任何包含文件的目录
    /// 都保留（可能是用户的旧数据，不能替用户做决定）。异常一律吞掉——清理属于尽力而为。
    /// </summary>
    private void TryRemoveEmptyLegacyDirs(string appRoot)
    {
        foreach (var name in new[] { "core", "logs", "shell" })
        {
            try
            {
                var dir = Path.Combine(appRoot, name);
                if (!Directory.Exists(dir))
                {
                    continue;
                }

                // 递归检查：只要有任何文件/子项就不动它。
                if (Directory.EnumerateFileSystemEntries(dir, "*", SearchOption.AllDirectories).Any())
                {
                    continue;
                }

                Directory.Delete(dir, recursive: true);
                _logger?.LogDebug("Removed empty legacy data directory {Dir}", dir);
            }
            catch (Exception ex)
            {
                _logger?.LogDebug(ex, "Failed to remove legacy data directory {Name}", name);
            }
        }
    }

    /// <summary>
    /// 开启新的核心生命周期：递增代号并清空旧账号的未结算设备意图。
    /// 调用方通常已持有 <see cref="_lifecycleGate"/>，这里用意图锁保护排序。
    /// </summary>
    private void BeginNewCoreLifecycle()
    {
        lock (_policyIntentGate)
        {
            Interlocked.Increment(ref _coreLifecycleEpoch);
            Interlocked.Increment(ref _peerPolicyMutationVersion);
            _policyIntents.Clear();
        }
    }

    /// <summary>排队/下沉前捕获代号；执行时若核心已换生命周期则拒绝写入新账号。</summary>
    private long CaptureCoreLifecycleEpoch()
    {
        lock (_policyIntentGate)
        {
            return _coreLifecycleEpoch;
        }
    }

    private void ThrowIfCoreLifecycleChanged(long epoch, string operation)
    {
        // 生命周期代号在 core 生命周期之外只在换账号/重初始化时递增，读取无需锁。
        if (Interlocked.Read(ref _coreLifecycleEpoch) != epoch)
        {
            throw new InvalidOperationException(
                $"{operation} was superseded by a Core lifecycle change; the queued operation was not sent to the new core.");
        }
    }

    /// <summary>
    /// 记录触发初始化的调用方上下文（生产路径 = 创建/使用服务的 UI 线程）。
    /// 只捕获一次：核心生命周期内 StateChanged 必须固定回到同一个线程。
    /// </summary>
    private void CaptureStateChangedContext()
    {
        if (_stateChangedContext is not null)
        {
            return;
        }

        _stateChangedContext = SynchronizationContext.Current;
    }

    private void SetState(CoreState s)
    {
        if (State == s)
        {
            return;
        }

        State = s;

        var context = _stateChangedContext;
        if (context is not null && !ReferenceEquals(SynchronizationContext.Current, context))
        {
            // 初始化/关闭体在线程池上运行，但订阅者（DispatcherTimer、绑定属性）有 UI 线程亲和性。
            // 把事件投递回捕获的上下文；状态本身已同步更新，读取 State 的调用方不受影响。
            try
            {
                context.Post(_ => StateChanged?.Invoke(s), null);
                return;
            }
            catch
            {
                // 上下文已销毁（退出中）：退回直接通知，至少不丢失最后一次状态迁移。
            }
        }

        StateChanged?.Invoke(s);
    }

    /// <summary>
    /// 统一的 Core envelope 解析入口：{"ok": true, "data": ...} 或 {"error": {"code", "message"}}。
    /// 只有 <c>ok</c> 为 true 才返回成功；此时 <paramref name="data"/> 为 data 节点反序列化的结果
    /// （没有 data 节点时为默认值）。
    /// </summary>
    private static bool TryParseEnvelope<T>(string? json, out T? data, out string? errorCode, out string? errorMessage)
    {
        data = default;
        errorCode = null;
        errorMessage = null;

        if (string.IsNullOrWhiteSpace(json))
        {
            errorMessage = "Empty JSON envelope";
            return false;
        }

        try
        {
            using var doc = JsonDocument.Parse(json);
            var root = doc.RootElement;

            if (root.ValueKind == JsonValueKind.Object
                && root.TryGetProperty("ok", out var okEl)
                && okEl.ValueKind == JsonValueKind.True)
            {
                if (root.TryGetProperty("data", out var dataEl))
                {
                    data = dataEl.Deserialize<T>(_parseOpts);
                }
                return true;
            }

            if (root.ValueKind == JsonValueKind.Object
                && root.TryGetProperty("error", out var errEl))
            {
                if (errEl.TryGetProperty("code", out var c)) errorCode = c.GetString();
                if (errEl.TryGetProperty("message", out var m)) errorMessage = m.GetString();
            }
            return false;
        }
        catch (Exception ex)
        {
            errorCode = "GEN_INVALID_MESSAGE";
            errorMessage = $"Invalid JSON envelope from core: {ex.Message}";
            return false;
        }
    }

    /// <summary>
    /// 要求 envelope 为成功；否则抛出带 Core 错误码/消息的统一异常。
    /// 句柄失效（<c>CORE_SHUTTING_DOWN</c>）同样走这里：调用方只会拿到异常，
    /// 不会因为句柄已经被释放而触发 use-after-free（核心文档 4.8.4）。
    /// </summary>
    private static void RequireOk(string? json, string operation)
    {
        if (!TryParseEnvelope<JsonElement>(json, out _, out var errorCode, out var errorMessage))
        {
            throw new InvalidOperationException(
                $"{operation} failed: {errorCode ?? CoreErrorCodes.Unknown} - {errorMessage ?? "Unknown error"}");
        }
    }

    /// <summary>
    /// <c>cb_init</c> 成功信封的 data 节点（核心文档 4.8.7）：
    /// <c>{"handle":"&lt;u64 十进制字符串&gt;","instance_id":"uuid","event_seq":0}</c>。
    /// <para>
    /// <c>handle</c> 按 <see cref="ulong"/> 反序列化：解析选项启用了
    /// <c>AllowReadingFromString</c>，因此十进制字符串与 JSON 数字都能读入，
    /// 但**绝不会**被当成可解引用的指针。
    /// </para>
    /// </summary>
    private sealed class CoreInitData
    {
        [JsonPropertyName("handle")]
        public ulong Handle
        {
            get; set;
        }

        [JsonPropertyName("instance_id")]
        public string? InstanceId
        {
            get; set;
        }

        [JsonPropertyName("event_seq")]
        public long EventSeq
        {
            get; set;
        }
    }

    /// <summary>
    /// 应用本次 init 返回的实例标识：持久化 <c>instance_id</c>，变化（含首次运行）即通知事件泵
    /// 清空全部本地投影并按新的 <c>event_seq</c> 重建水位（核心文档 4.8.1）。
    /// </summary>
    private async Task ApplyCoreInstanceAsync(CoreInitData initData)
    {
        const string InstanceIdKey = "Core_InstanceId";

        var instanceId = initData.InstanceId ?? string.Empty;
        string? previous = null;
        try
        {
            previous = await _localSettingsService.ReadSettingAsync<string>(InstanceIdKey).ConfigureAwait(true);
        }
        catch (Exception ex)
        {
            _logger?.LogWarning(ex, "Failed to read the persisted core instance_id; treating it as unknown.");
        }

        var firstRun = string.IsNullOrEmpty(previous);
        var instanceChanged = !firstRun
            && !string.Equals(previous, instanceId, StringComparison.Ordinal);

        // 首次运行或 instance_id 变化（= Core 重建：账号切换/重启）都必须丢弃本地投影，
        // 再按新的 event_seq 重建水位（核心文档 4.8.1）。
        // 首次运行同样清空：无成本，且能清掉上次进程残留的投影。
        _eventPump.SetCoreInstance(instanceId, initData.EventSeq, resetProjections: firstRun || instanceChanged);

        Diagnostics.CoreInstanceId = instanceId;

        if (firstRun || instanceChanged)
        {
            try
            {
                await _localSettingsService.SaveSettingAsync(InstanceIdKey, instanceId).ConfigureAwait(true);
            }
            catch (Exception ex)
            {
                // 持久化失败不影响本次运行：本次投影已按新实例清空，最坏情况是下次多清一次。
                _logger?.LogWarning(ex, "Failed to persist the core instance_id.");
            }

            _logger?.LogInformation(
                instanceChanged
                    ? "Core instance_id changed ({Previous} -> {Current}); local projections were cleared."
                    : "Core instance_id recorded: {Current}",
                previous ?? "(none)",
                instanceId);
        }
    }

    /// <summary>
    /// cb_list_peers 返回的原始设备 DTO。字段名与 Core JSON 一致，再映射到 <see cref="Core.Models.Events.PeerMetaPayload"/>。
    /// </summary>
    private sealed class PeerDto
    {
        public PeerDto()
        {
        }

        [JsonPropertyName("device_id")]
        public string? DeviceId
        {
            get; set;
        }

        [JsonPropertyName("device_name")]
        public string? DeviceName
        {
            get; set;
        }

        [JsonPropertyName("state")]
        public string? State
        {
            get; set;
        }

        [JsonPropertyName("last_seen_ts_ms")]
        public long? LastSeenTsMs
        {
            get; set;
        }

        [JsonPropertyName("share_to_peer")]
        public bool? ShareToPeer
        {
            get; set;
        }

        [JsonPropertyName("accept_from_peer")]
        public bool? AcceptFromPeer
        {
            get; set;
        }
    }

    public string GetDiagnosticsText()
    {
        return Diagnostics.ToClipboardText();
    }

    /// <summary>
    /// 本地采集命令（核心文档 4.5.1）：同步只拿到“是否接受”与 <c>request_id</c>，
    /// sha256/落库/落盘都在 Core 的 ingest 管道内完成，绝不占用调用方线程。
    /// 结果事件：<c>ITEM_META_ADDED{origin:local}</c> 或 <c>INGEST_REJECTED{request_id,code}</c>。
    /// </summary>
    public async Task<IngestAck> IngestLocalCopy(string snapshotJson)
    {
        if (State != CoreState.Ready)
        {
            // 句柄不可用/已关停：按 CORE_SHUTTING_DOWN 语义拒绝，不重试、不推进任何状态。
            return IngestAck.Reject(CoreErrorCodes.CoreShuttingDown, "Core is not ready");
        }

        return await Task.Run(() =>
        {
            try
            {
                var ptr = IntPtr.Zero;
                if (!TryUseHandle(h =>
                    {
                        // 调用 Core FFI；返回指针在锁外读取并释放
                        ptr = CoreInterop.cb_ingest_local_copy(h, snapshotJson);
                        return true;
                    }))
                {
                    return IngestAck.Reject(CoreErrorCodes.CoreShuttingDown, "Core handle became invalid");
                }

                // 成功：{"ok":true,"data":{"request_id":"uuid"}}
                // 失败：{"ok":false,"error":{"code":...,"message":...}}（入口层错误，业务拒绝走事件）
                var envelopeJson = CoreInterop.PtrToStringAndFree(ptr);
                if (!TryParseEnvelope<JsonElement>(envelopeJson, out var dataEl, out var errorCode, out var errorMessage))
                {
                    _logger?.LogWarning(
                        "IngestLocalCopy rejected by core: {Code} - {Message}",
                        errorCode ?? CoreErrorCodes.Unknown,
                        errorMessage ?? "Unknown error");
                    System.Diagnostics.Debug.WriteLine(
                        $"[CoreHostService] IngestLocalCopy rejected: {errorCode} - {errorMessage}");
                    return IngestAck.Reject(errorCode, errorMessage);
                }

                var requestId = dataEl.ValueKind == JsonValueKind.Object
                    && dataEl.TryGetProperty("request_id", out var requestIdEl)
                    && requestIdEl.ValueKind == JsonValueKind.String
                    ? requestIdEl.GetString()
                    : null;

                if (string.IsNullOrWhiteSpace(requestId))
                {
                    // 契约要求 data 必带 request_id（核心文档 4.8.7）：它是与 INGEST_REJECTED
                    // 匹配的唯一键。缺失即协议不符，不能降级成"接受但没有 id"。
                    return IngestAck.Reject(
                        CoreErrorCodes.ProtocolMismatch,
                        "cb_ingest_local_copy returned no request_id");
                }

                return IngestAck.Ok(requestId);
            }
            catch (Exception ex)
            {
                _logger?.LogWarning(ex, "IngestLocalCopy failed");
                System.Diagnostics.Debug.WriteLine($"IngestLocalCopy failed: {ex}");
                return IngestAck.Reject(CoreErrorCodes.Unknown, ex.Message);
            }
        });
    }

    public async Task<HistoryPage> ListHistoryAsync(HistoryQuery query)
    {
        if (State != CoreState.Ready)
        {
            return new HistoryPage();
        }

        return await Task.Run(() =>
        {
            try
            {
                var queryJson = JsonSerializer.Serialize(query, _jsonOpts);
                var ptr = IntPtr.Zero;
                if (!TryUseHandle(h =>
                    {
                        ptr = CoreInterop.cb_list_history(h, queryJson);
                        return true;
                    }))
                {
                    return new HistoryPage();
                }

                var json = CoreInterop.PtrToStringAndFree(ptr);
                if (string.IsNullOrEmpty(json))
                {
                    return new HistoryPage();
                }

                return TryParseEnvelope<HistoryPage>(json, out var page, out _, out _) && page is not null
                    ? page
                    : new HistoryPage();
            }
            catch (Exception ex)
            {
                System.Diagnostics.Debug.WriteLine($"ListHistoryAsync failed: {ex.Message}");
                return new HistoryPage();
            }
        });
    }

    /// <summary>
    /// 从设置中读取 DeviceId，如果没有则生成一个新的并保存
    /// </summary>
    private async Task<string> GetOrCreateDeviceIdAsync()
    {
        const string Key = "Core_DeviceId";

        // 尝试读取
        var id = await _localSettingsService.ReadSettingAsync<string>(Key);

        // 如果为空，说明是第一次运行，生成一个新的
        if (string.IsNullOrEmpty(id))
        {
            id = Guid.NewGuid().ToString(); // 生成 UUID
            await _localSettingsService.SaveSettingAsync(Key, id); // 保存回去
        }

        return id;
    }

    /// <summary>
    /// 获取当前语言设置
    /// </summary>
    private string GetCurrentLanguage()
    {
        try
        {
            var loc = Localizer.Get();
            return loc.GetCurrentLanguage();
        }
        catch
        {
            return "en-US";
        }
    }

    public async Task<string> EnsureContentCachedAsync(string itemId, string? fileId = null)
    {
        return await Task.Run(() =>
        {
            var req = new
            {
                item_id = itemId,
                file_id = fileId,
                part = "content"
            };
            var requestJson = JsonSerializer.Serialize(req, _jsonOpts);

            var resPtr = IntPtr.Zero;
            if (!TryUseHandle(h =>
                {
                    resPtr = CoreInterop.cb_ensure_content_cached(h, requestJson);
                    return true;
                }))
            {
                throw new InvalidOperationException("ensure_content_cached failed: Core is not ready");
            }

            var resJson = CoreInterop.PtrToStringAndFree(resPtr);

            if (!TryParseEnvelope<JsonElement>(resJson, out var dataEl, out var errCode, out var errMsg))
            {
                throw new Exception($"ensure_content_cached failed: {errCode} - {errMsg}: {resJson}");
            }

            if (dataEl.ValueKind != JsonValueKind.Object
                || !dataEl.TryGetProperty("transfer_id", out var tidEl)
                || string.IsNullOrWhiteSpace(tidEl.GetString()))
            {
                throw new Exception($"ensure_content_cached missing transfer_id: {resJson}");
            }

            return tidEl.GetString()!;
        });
    }

    /// <summary>
    /// 查询设备列表（从核心）。FFI 与 JSON 解析都在线程池执行，UI 线程只 await。
    /// </summary>
    public Task<List<Core.Models.Events.PeerMetaPayload>> ListPeersAsync()
    {
        // 直接返回任务：调用方在 UI 线程触发时不会先跑 State 检查/FFI。
        return Task.Run(ListPeersCore);
    }

    private List<Core.Models.Events.PeerMetaPayload> ListPeersCore()
    {
        if (State != CoreState.Ready)
        {
            return new List<Core.Models.Events.PeerMetaPayload>();
        }

        try
        {
            // 目标态签名：cb_list_peers(handle, query_json)；query_json: {after_seq?:u64}
            // data: {peers:[PeerStatus], next_seq:u64}（核心文档 4.8.7）。
            // 设备页每次都需要全量快照，传空对象等价于 after_seq=0（首拉）；
            // next_seq 水位暂不消费（设备数少，全量快照足够，且授权仍以 Core 为准）。
            var queryJson = "{}";

            var ptr = IntPtr.Zero;
            if (!TryUseHandle(h =>
                {
                    ptr = CoreInterop.cb_list_peers(h, queryJson);
                    return true;
                }))
            {
                return new List<Core.Models.Events.PeerMetaPayload>();
            }

            var json = CoreInterop.PtrToStringAndFree(ptr);

            if (string.IsNullOrEmpty(json))
                return new List<Core.Models.Events.PeerMetaPayload>();

            if (!TryParseEnvelope<JsonElement>(json, out var dataEl, out _, out _))
                return new List<Core.Models.Events.PeerMetaPayload>();

            var dtos = ReadPeerRows(dataEl);
            if (dtos is null)
                return new List<Core.Models.Events.PeerMetaPayload>();

            var peers = new List<Core.Models.Events.PeerMetaPayload>(dtos.Count);
            foreach (var dto in dtos)
            {
                // 与旧的逐字段解析保持一致：缺失字段走默认值，state == "Online" 即在线。
                var stateStr = dto.State ?? "Offline";
                peers.Add(new Core.Models.Events.PeerMetaPayload
                {
                    DeviceId = dto.DeviceId ?? string.Empty,
                    Name = dto.DeviceName ?? "Unknown",
                    IsOnline = stateStr == "Online",
                    LastSeen = dto.LastSeenTsMs ?? 0,
                    ShareToPeer = dto.ShareToPeer ?? true,
                    AcceptFromPeer = dto.AcceptFromPeer ?? true,
                    ConnectionState = stateStr,
                });
            }

            return peers;
        }
        catch (Exception ex)
        {
            System.Diagnostics.Debug.WriteLine($"ListPeers failed: {ex}");
            return new List<Core.Models.Events.PeerMetaPayload>();
        }
    }

    /// <summary>
    /// <c>cb_list_peers</c> 的 data 节点（核心文档 4.8.7）：<c>{peers:[PeerStatus], next_seq:u64}</c>。
    /// </summary>
    private sealed class PeerPageDto
    {
        [JsonPropertyName("peers")]
        public List<PeerDto>? Peers
        {
            get; set;
        }

        [JsonPropertyName("next_seq")]
        public ulong NextSeq
        {
            get; set;
        }
    }

    /// <summary>
    /// 读取设备行。data 是 <c>{peers:[PeerStatus], next_seq:u64}</c>（头文件 / 核心文档 4.8.7）；
    /// FFI 统一返回该对象形状；不兼容裸数组（双形态只会掩盖协议漂移）。
    /// </summary>
    private static List<PeerDto>? ReadPeerRows(JsonElement dataEl)
    {
        if (dataEl.ValueKind != JsonValueKind.Object)
        {
            System.Diagnostics.Debug.WriteLine(
                $"ListPeers payload is not an object: {dataEl.ValueKind}");
            return null;
        }

        try
        {
            return dataEl.Deserialize<PeerPageDto>(_parseOpts)?.Peers;
        }
        catch (JsonException ex)
        {
            System.Diagnostics.Debug.WriteLine($"ListPeers payload parse failed: {ex.Message}");
        }

        return null;
    }

    /// <summary>
    /// 设置单个设备策略。所有策略写共享一个 Core 级串行任务尾：调用顺序 = 执行顺序，
    /// 且绝不会在 UI 线程同步执行 FFI。
    /// </summary>
    public Task SetPeerPolicyAsync(string peerId, bool? shareTo, bool? acceptFrom)
    {
        Task writeTask;
        long sequence;
        long epoch;

        // 意图登记、生命周期代号与排队放在同一把锁里：并发调用时“用户意图顺序”和
        // “FFI 执行顺序”一致，且排队的旧账号操作不会串到新生命周期。
        lock (_policyIntentGate)
        {
            epoch = _coreLifecycleEpoch;
            sequence = _policyIntents.Record(peerId, shareTo, acceptFrom);
            // 入队即失效：刷新可能已经读完旧快照/旧 overlay，不能让它在用户点击之后再落旧值。
            Interlocked.Increment(ref _peerPolicyMutationVersion);
            writeTask = _policyWrites.Enqueue(() =>
            {
                ThrowIfCoreLifecycleChanged(epoch, "SetPeerPolicy");
                SetPeerPolicyCore(peerId, shareTo, acceptFrom, epoch);
                return Task.CompletedTask;
            });
        }

        return SettlePolicyIntentAsync(writeTask, peerId, shareTo.HasValue, acceptFrom.HasValue, sequence);
    }

    /// <summary>
    /// 等待单次策略写入结束并清理对应意图；成功/失败都清理，失败异常继续抛给调用方。
    /// 只清理“仍是该次意图”的字段，旧写入结束不会清掉用户后来更新的意图。
    /// </summary>
    private async Task SettlePolicyIntentAsync(
        Task writeTask,
        string peerId,
        bool shareChanged,
        bool acceptChanged,
        long sequence)
    {
        try
        {
            await writeTask.ConfigureAwait(false);
        }
        finally
        {
            lock (_policyIntentGate)
            {
                _policyIntents.Settle(peerId, shareChanged, acceptChanged, sequence);
                // 结算（成功或失败）会移除 overlay；已读旧快照的刷新必须作废。
                Interlocked.Increment(ref _peerPolicyMutationVersion);
            }
        }
    }

    public bool TryGetPendingPeerPolicy(string peerId, out bool? shareTo, out bool? acceptFrom)
    {
        lock (_policyIntentGate)
        {
            return _policyIntents.TryGet(peerId, out shareTo, out acceptFrom);
        }
    }

    public long PeerPolicyMutationVersion
    {
        get
        {
            lock (_policyIntentGate)
            {
                return _peerPolicyMutationVersion;
            }
        }
    }

    private void SetPeerPolicyCore(string peerId, bool? shareTo, bool? acceptFrom, long lifecycleEpoch)
    {
        if (State != CoreState.Ready)
        {
            throw new InvalidOperationException("Core is not ready");
        }

        try
        {
            var policy = new
            {
                peer_id = peerId,
                share_to_peer = shareTo,
                accept_from_peer = acceptFrom
            };

            var json = JsonSerializer.Serialize(policy, _jsonOpts);

            var ptr = IntPtr.Zero;
            if (!TryUseHandleForLifecycle(lifecycleEpoch, "SetPeerPolicy", h =>
                {
                    ptr = CoreInterop.cb_set_peer_policy(h, json);
                    return true;
                }))
            {
                throw new InvalidOperationException("Core is not ready");
            }

            RequireOk(CoreInterop.PtrToStringAndFree(ptr), "SetPeerPolicy");
        }
        catch (Exception ex)
        {
            System.Diagnostics.Debug.WriteLine($"SetPeerPolicy failed: {ex}");
            throw;
        }
    }

    public Task ClearPeerFingerprintAsync(string peerId)
    {
        var epoch = CaptureCoreLifecycleEpoch();
        return Task.Run(() =>
        {
            ThrowIfCoreLifecycleChanged(epoch, "ClearPeerFingerprint");
            ClearPeerFingerprintCore(peerId, epoch);
        });
    }

    private void ClearPeerFingerprintCore(string peerId, long lifecycleEpoch)
    {
        try
        {
            var request = new
            {
                peer_id = peerId
            };

            var json = JsonSerializer.Serialize(request, _jsonOpts);

            var ptr = IntPtr.Zero;
            if (!TryUseHandleForLifecycle(lifecycleEpoch, "ClearPeerFingerprint", h =>
                {
                    ptr = CoreInterop.cb_clear_peer_fingerprint(h, json);
                    return true;
                }))
            {
                throw new InvalidOperationException("Core not initialized");
            }

            RequireOk(CoreInterop.PtrToStringAndFree(ptr), "ClearPeerFingerprint");
        }
        catch (Exception ex)
        {
            System.Diagnostics.Debug.WriteLine($"ClearPeerFingerprint failed: {ex}");
            throw;
        }
    }

    public Task ClearLocalCertAsync()
    {
        var epoch = CaptureCoreLifecycleEpoch();
        return Task.Run(() =>
        {
            ThrowIfCoreLifecycleChanged(epoch, "ClearLocalCert");
            ClearLocalCertCore(epoch);
        });
    }

    private void ClearLocalCertCore(long lifecycleEpoch)
    {
        try
        {
            var ptr = IntPtr.Zero;
            if (!TryUseHandleForLifecycle(lifecycleEpoch, "ClearLocalCert", h =>
                {
                    ptr = CoreInterop.cb_clear_local_cert(h);
                    return true;
                }))
            {
                throw new InvalidOperationException("Core not initialized");
            }

            RequireOk(CoreInterop.PtrToStringAndFree(ptr), "ClearLocalCert");
        }
        catch (Exception ex)
        {
            System.Diagnostics.Debug.WriteLine($"ClearLocalCert failed: {ex}");
            throw;
        }
    }

    public Task DeleteItemLocalAsync(string itemId)
    {
        if (State != CoreState.Ready)
            throw new InvalidOperationException("Core is not ready");

        return Task.Run(() =>
        {
            var itemIdJson = JsonSerializer.Serialize(new { item_id = itemId }, _jsonOpts);

            var ptr = IntPtr.Zero;
            if (!TryUseHandle(h =>
                {
                    ptr = CoreInterop.cb_delete_item_local(h, itemIdJson);
                    return true;
                }))
            {
                throw new InvalidOperationException("Core is not ready");
            }

            RequireOk(CoreInterop.PtrToStringAndFree(ptr), "DeleteItemLocal");
        });
    }

    public Task DeleteItemGlobalAsync(string itemId)
    {
        if (State != CoreState.Ready)
            throw new InvalidOperationException("Core is not ready");

        return Task.Run(() =>
        {
            var itemIdJson = JsonSerializer.Serialize(new { item_id = itemId }, _jsonOpts);

            var ptr = IntPtr.Zero;
            if (!TryUseHandle(h =>
                {
                    ptr = CoreInterop.cb_delete_item_global(h, itemIdJson);
                    return true;
                }))
            {
                throw new InvalidOperationException("Core is not ready");
            }

            RequireOk(CoreInterop.PtrToStringAndFree(ptr), "DeleteItemGlobal");
        });
    }

    // ==========================================================
    // 9. 日志 (Logs) - UI 层通过 Core Bridge 访问，不再直接调用 CoreInterop
    // ==========================================================

    /// <summary>
    /// 调用 cb_logs_write 写入一条日志；返回核心分配的日志 ID，核心未就绪时返回 0。
    /// 线程安全，可在后台线程调用。
    /// </summary>
    public Task<long> WriteLogAsync(int level, string component, string category, string messageEn,
        string? messageZhCn = null, string? exception = null, string? propsJson = null, long tsUtc = 0)
    {
        if (State != CoreState.Ready)
        {
            return Task.FromResult(0L);
        }

        return Task.Run(() =>
        {
            long id = 0;
            if (!TryUseHandle(h =>
                {
                    id = WriteLogCore(h, level, component, category, messageEn, messageZhCn, exception, propsJson, tsUtc);
                    return true;
                }))
            {
                return 0L;
            }

            return id;
        });
    }

    public Task<List<LogRow>> QueryLogsLatestAsync(int levelMin, string? like, int limit, string? lang = null)
    {
        return QueryLogsAsync("cb_logs_query_latest", h =>
        {
            var rc = CoreInterop.LogsQueryLatestRaw(h, levelMin, like, limit, lang, out var ptr);
            return (rc, ptr);
        });
    }

    public Task<List<LogRow>> QueryLogsAfterIdAsync(long afterId, int levelMin, string? like, int limit, string? lang = null)
    {
        return QueryLogsAsync("cb_logs_query_after_id", h =>
        {
            var rc = CoreInterop.LogsQueryAfterIdRaw(h, afterId, levelMin, like, limit, lang, out var ptr);
            return (rc, ptr);
        });
    }

    public Task<List<LogRow>> QueryLogsBeforeIdAsync(long beforeId, int levelMin, string? like, int limit, string? lang = null)
    {
        return QueryLogsAsync("cb_logs_query_before_id", h =>
        {
            var rc = CoreInterop.LogsQueryBeforeIdRaw(h, beforeId, levelMin, like, limit, lang, out var ptr);
            return (rc, ptr);
        });
    }

    public Task<List<LogRow>> QueryLogsRangeAsync(long startMs, long endMs, int levelMin, string? like, int limit, int offset, string? lang = null)
    {
        return QueryLogsAsync("cb_logs_query_range", h =>
        {
            var rc = CoreInterop.LogsQueryRangeRaw(h, startMs, endMs, levelMin, like, limit, offset, lang, out var ptr);
            return (rc, ptr);
        });
    }

    /// <summary>
    /// 日志查询的统一骨架：句柄锁内只做 P/Invoke 并接管返回指针，JSON 解析在锁外完成。
    /// </summary>
    private Task<List<LogRow>> QueryLogsAsync(string operation, Func<ulong, (int Rc, IntPtr JsonPtr)> invoke)
    {
        if (State != CoreState.Ready)
        {
            return Task.FromResult(new List<LogRow>());
        }

        return Task.Run(() =>
        {
            var result = (Rc: 0, JsonPtr: IntPtr.Zero);
            if (!TryUseHandle(h =>
                {
                    result = invoke(h);
                    return true;
                }))
            {
                return new List<LogRow>();
            }

            var json = CoreInterop.PtrToStringAndFree(result.JsonPtr);
            if (result.Rc != 0)
            {
                throw new Exception($"{operation} failed: {result.Rc}");
            }

            return TryParseEnvelope<List<LogRow>>(json, out var rows, out _, out _) && rows is not null
                ? rows
                : new List<LogRow>();
        });
    }

    public Task<long> DeleteLogsBeforeAsync(long cutoffMs)
    {
        if (State != CoreState.Ready)
        {
            return Task.FromResult(0L);
        }

        return Task.Run(() =>
        {
            long deleted = 0;
            var rc = 0;
            if (!TryUseHandle(h =>
                {
                    rc = CoreInterop.cb_logs_delete_before(h, cutoffMs, out deleted);
                    return true;
                }))
            {
                return 0L;
            }

            if (rc != 0)
            {
                throw new Exception($"cb_logs_delete_before failed: {rc}");
            }

            return deleted;
        });
    }

    public Task<long> DeleteLogsByIdsAsync(long[] ids)
    {
        if (ids is null)
        {
            throw new ArgumentNullException(nameof(ids));
        }

        if (State != CoreState.Ready)
        {
            return Task.FromResult(0L);
        }

        return Task.Run(() =>
        {
            var idsJson = JsonSerializer.Serialize(ids);

            long deleted = 0;
            var rc = 0;
            if (!TryUseHandle(h =>
                {
                    rc = CoreInterop.cb_logs_delete_by_ids(h, idsJson, out deleted);
                    return true;
                }))
            {
                return 0L;
            }

            if (rc != 0)
            {
                throw new Exception($"cb_logs_delete_by_ids failed: {rc}");
            }

            return deleted;
        });
    }

    public Task<LogStats> GetLogsStatsAsync()
    {
        if (State != CoreState.Ready)
        {
            return Task.FromResult(new LogStats());
        }

        return Task.Run(() =>
        {
            var ptr = IntPtr.Zero;
            var rc = 0;
            if (!TryUseHandle(h =>
                {
                    rc = CoreInterop.cb_logs_stats(h, out ptr);
                    return true;
                }))
            {
                return new LogStats();
            }

            var json = CoreInterop.PtrToStringAndFree(ptr);
            if (rc != 0)
            {
                throw new Exception($"cb_logs_stats failed: {rc}");
            }

            return TryParseEnvelope<LogStats>(json, out var stats, out _, out _) && stats is not null
                ? stats
                : new LogStats();
        });
    }

    public Task<SourceStats> GetLogsSourceStatsAsync()
    {
        if (State != CoreState.Ready)
        {
            return Task.FromResult(new SourceStats());
        }

        return Task.Run(() =>
        {
            var ptr = IntPtr.Zero;
            var rc = 0;
            if (!TryUseHandle(h =>
                {
                    rc = CoreInterop.cb_logs_source_stats(h, out ptr);
                    return true;
                }))
            {
                return new SourceStats();
            }

            var json = CoreInterop.PtrToStringAndFree(ptr);
            if (rc != 0)
            {
                throw new Exception($"cb_logs_source_stats failed: {rc}");
            }

            return TryParseEnvelope<SourceStats>(json, out var stats, out _, out _) && stats is not null
                ? stats
                : new SourceStats();
        });
    }

    public Task<bool> ClearLogsDbAsync()
    {
        if (State != CoreState.Ready)
        {
            return Task.FromResult(false);
        }

        return Task.Run(() =>
        {
            var ptr = IntPtr.Zero;
            if (!TryUseHandle(h =>
                {
                    ptr = CoreInterop.cb_clear_logs_db(h);
                    return true;
                }))
            {
                return false;
            }

            RequireOk(CoreInterop.PtrToStringAndFree(ptr), "ClearLogsDb");
            return true;
        });
    }

    // ==========================================================
    // 10. 统计与清库 (Stats / Database) - UI 层通过 Core Bridge 访问
    // ==========================================================

    public Task<CacheStatsResult> QueryCacheStatsAsync(long startTsMs = 0, long endTsMs = 0, int bucketSec = 10)
    {
        return QueryStatsAsync("cb_query_cache_stats", startTsMs, endTsMs, bucketSec, (ulong h, string json) => CoreInterop.cb_query_cache_stats(h, json), () => new CacheStatsResult());
    }

    public Task<NetworkStatsResult> QueryNetStatsAsync(long startTsMs = 0, long endTsMs = 0, int bucketSec = 10)
    {
        return QueryStatsAsync("cb_query_net_stats", startTsMs, endTsMs, bucketSec, (ulong h, string json) => CoreInterop.cb_query_net_stats(h, json), () => new NetworkStatsResult());
    }

    public Task<ActivityStatsResult> QueryActivityStatsAsync(long startTsMs = 0, long endTsMs = 0, int bucketSec = 60)
    {
        return QueryStatsAsync("cb_query_activity_stats", startTsMs, endTsMs, bucketSec, (ulong h, string json) => CoreInterop.cb_query_activity_stats(h, json), () => new ActivityStatsResult());
    }

    private Task<T> QueryStatsAsync<T>(string operation, long startTsMs, long endTsMs, int bucketSec,
        Func<ulong, string, IntPtr> invoke, Func<T> emptyFactory)
        where T : class
    {
        if (State != CoreState.Ready)
        {
            return Task.FromResult(emptyFactory());
        }

        return Task.Run(() =>
        {
            var query = new
            {
                start_ts_ms = startTsMs,
                end_ts_ms = endTsMs,
                bucket_sec = bucketSec
            };
            var queryJson = JsonSerializer.Serialize(query, _jsonOpts);

            var ptr = IntPtr.Zero;
            if (!TryUseHandle(h =>
                {
                    ptr = invoke(h, queryJson);
                    return true;
                }))
            {
                return emptyFactory();
            }

            var json = CoreInterop.PtrToStringAndFree(ptr);
            return TryParseEnvelope<T>(json, out var stats, out _, out _) && stats is not null
                ? stats
                : emptyFactory();
        });
    }

    public Task<bool> ClearCoreDbAsync()
    {
        if (State != CoreState.Ready)
        {
            return Task.FromResult(false);
        }

        return Task.Run(() =>
        {
            var ptr = IntPtr.Zero;
            if (!TryUseHandle(h =>
                {
                    ptr = CoreInterop.cb_clear_core_db(h);
                    return true;
                }))
            {
                return false;
            }

            RequireOk(CoreInterop.PtrToStringAndFree(ptr), "ClearCoreDb");
            return true;
        });
    }

    public Task<bool> ClearCacheAsync()
    {
        if (State != CoreState.Ready)
        {
            return Task.FromResult(false);
        }

        return Task.Run(() =>
        {
            var ptr = IntPtr.Zero;
            if (!TryUseHandle(h =>
                {
                    ptr = CoreInterop.cb_clear_cache(h);
                    return true;
                }))
            {
                return false;
            }

            RequireOk(CoreInterop.PtrToStringAndFree(ptr), "ClearCache");
            return true;
        });
    }

    public Task<BackupInfo> ExportBackupAsync(string destDir, bool includeContent)
    {
        if (State != CoreState.Ready)
        {
            throw new InvalidOperationException("Core is not ready");
        }

        if (string.IsNullOrWhiteSpace(destDir))
        {
            throw new ArgumentException("Backup destination must not be empty.", nameof(destDir));
        }

        return Task.Run(() =>
        {
            var request = new
            {
                dest_dir = destDir,
                include_content = includeContent
            };
            var requestJson = JsonSerializer.Serialize(request, _jsonOpts);

            var ptr = IntPtr.Zero;
            if (!TryUseHandle(h =>
                {
                    ptr = CoreInterop.cb_export_backup(h, requestJson);
                    return true;
                }))
            {
                throw new InvalidOperationException("Core is not ready");
            }

            var json = CoreInterop.PtrToStringAndFree(ptr);
            if (!TryParseEnvelope<BackupInfo>(json, out var info, out var errCode, out var errMsg)
                || info is null)
            {
                throw new InvalidOperationException(
                    $"ExportBackup failed: {errCode ?? "UNKNOWN"} - {errMsg ?? "Unknown error"}");
            }

            return info;
        });
    }

    /// <summary>
    /// `cb_init` 与 `cb_restore_backup` **共用**的目标目录解析（唯一出处）。
    ///
    /// 恢复会把 <c>data_dir</c> 整个 rename 替换，因此两侧必须拿到同一对目录：
    /// 否则恢复会换掉一个 Core 根本不使用的目录，用户看到“恢复成功”但数据没变。
    /// MSIX 走应用容器的 LocalFolder/LocalCacheFolder（与 <c>cb_init</c> 当年的分支一致）。
    /// </summary>
    private static (string DataDir, string CacheDir) ResolveCoreDataDirs(CoreConfigBuilder.Paths paths)
    {
        if (RuntimeHelper.IsMSIX)
        {
            return (ApplicationData.Current.LocalFolder.Path, ApplicationData.Current.LocalCacheFolder.Path);
        }

        Directory.CreateDirectory(paths.DataDir);
        Directory.CreateDirectory(paths.CacheDir);
        return (paths.DataDir, paths.CacheDir);
    }

    /// <summary>
    /// 从备份**覆盖式恢复**（F3 的 pre-init 入口 <c>cb_restore_backup</c>）。
    ///
    /// <para>编排（顺序不能变，每一步都是恢复契约的一部分）：</para>
    /// <list type="number">
    ///   <item>先关闭 Core（`cb_shutdown` + 句柄清零）：恢复会 rename 整个 `data_dir`，
    ///         而运行中的 Core 正持有 `core.db`/`logs.db` 的连接与 WAL；</item>
    ///   <item>在**没有句柄**的前提下调用 `cb_restore_backup`（与 `cb_init` 同级的静态入口），
    ///         路径用 <see cref="ResolveCoreDataDirs"/>（与 `cb_init` 同一对目录），
    ///         `overwrite = true`（用户已在 UI 里确认覆盖）；</item>
    ///   <item>恢复成功后重新 `cb_init`：新的 `instance_id` 会让外壳整体丢弃旧投影
    ///         （核心文档 4.8.1），因此不需要额外刷新页面。</item>
    /// </list>
    ///
    /// <para>失败语义：<c>cb_restore_backup</c> 本身是原子的（先复制到
    /// `<data>.restore-partial` 再 rename，失败会把旧目录换回来），所以**失败时原数据
    /// 仍在**；本方法只负责把错误原样抛出（`CORE_BUSY` / `INVALID_MESSAGE` /
    /// `INTERNAL_ERROR`），并在失败后把 Core 重新拉起来（尽量恢复可用性）。</para>
    /// </summary>
    public async Task<RestoreBackupInfo> RestoreBackupAsync(string backupDir, CancellationToken ct = default)
    {
        if (string.IsNullOrWhiteSpace(backupDir))
        {
            throw new ArgumentException("Backup directory must not be empty.", nameof(backupDir));
        }

        CaptureStateChangedContext();
        await _lifecycleGate.WaitAsync(ct).ConfigureAwait(true);
        try
        {
            // 1) 停 Core：恢复必须在“地板上没人站着”的时候换地板。
            await ShutdownCoreAsync(ct).ConfigureAwait(true);

            // 2) 恢复（无句柄、纯 FFI）+ 3) 重新 init。这两步都在线程池里跑，
            //    UI 线程只 await（与 InitializeCoreAsync 的下沉口径一致）。
            RestoreBackupInfo restore;
            try
            {
                restore = await Task.Run(() => RestoreBackupCore(backupDir), ct).ConfigureAwait(true);
            }
            catch
            {
                // 恢复失败：cb_restore_backup 是原子的（失败零改动，原数据仍在），
                // 这里把 Core 拉回可用状态再抛，避免用户停在“Core 已关闭”的死状态。
                await InitializeCoreAsync(ct).ConfigureAwait(true);
                throw;
            }

            // 恢复成功后无论如何都要把 Core 拉起来：用户点的是“恢复并重启”，
            // 停在 NotLoaded 会让应用看起来彻底坏了。
            await InitializeCoreAsync(ct).ConfigureAwait(true);

            return restore;
        }
        finally
        {
            _lifecycleGate.Release();
        }
    }

    /// <summary>
    /// 恢复的 FFI 部分（必须在线程池执行：目录 IO + SQLite 探测）。
    /// </summary>
    private RestoreBackupInfo RestoreBackupCore(string backupDir)
    {
        var dataRoot = _dataRootProvider.Current;
        var paths = _cfgBuilder.BuildPaths(dataRoot);
        var (dataDir, cacheDir) = ResolveCoreDataDirs(paths);

        var request = new
        {
            backup_dir = backupDir,
            data_dir = dataDir,
            cache_dir = cacheDir,
            overwrite = true
        };
        var requestJson = JsonSerializer.Serialize(request, _jsonOpts);

        IntPtr ptr;
        try
        {
            ptr = CoreInterop.cb_restore_backup(requestJson);
        }
        catch (Exception ex)
        {
            // DLL/符号缺失（旧 core 不会被这条路径碰到，但要给出可诊断的原因）。
            throw new InvalidOperationException($"RestoreBackup failed to call core: {ex.Message}", ex);
        }

        var json = CoreInterop.PtrToStringAndFree(ptr);
        if (!TryParseEnvelope<RestoreBackupInfo>(json, out var info, out var errCode, out var errMsg)
            || info is null)
        {
            throw new InvalidOperationException(
                $"RestoreBackup failed: {errCode ?? "UNKNOWN"} - {errMsg ?? "Unknown error"}");
        }

        _logger?.LogInformation(
            "Backup restored into {DataDir} (replaced_existing={Replaced}, core_db={CoreDb} bytes)",
            info.DataDir,
            info.ReplacedExisting,
            info.CoreDbBytes);
        return info;
    }

    private static long WriteLogCore(ulong handle, int level, string component, string category, string messageEn,
        string? messageZhCn, string? exception, string? propsJson, long tsUtc)
    {
        var rc = CoreInterop.LogsWriteRaw(handle, level, component, category, messageEn, messageZhCn, exception, propsJson, tsUtc, out var id);
        if (rc != 0)
        {
            throw new Exception($"cb_logs_write failed: {rc}");
        }

        return id;
    }

}

/// <summary>
/// 串行任务尾：后一个操作只在前一个结束后开始，顺序 = 入队顺序。
/// 前一个失败不会阻塞后一个（异常只传给该次调用方）。用于 Core 级设备策略写入，
/// 避免跨页面/跨 ViewModel 各自起消费者导致写入重排。
/// </summary>
internal sealed class SerializedTaskTail
{
    private readonly object _gate = new();
    private Task _tail = Task.CompletedTask;

    public bool IsIdle
    {
        get
        {
            lock (_gate)
            {
                return _tail.IsCompleted;
            }
        }
    }

    public Task Enqueue(Func<Task> operation)
    {
        ArgumentNullException.ThrowIfNull(operation);

        lock (_gate)
        {
            // 不访问 _tail.Exception：前一次成功/失败都应让下一次继续排队。
            var next = _tail.ContinueWith(
                _ => operation(),
                CancellationToken.None,
                TaskContinuationOptions.DenyChildAttach,
                TaskScheduler.Default).Unwrap();

            _tail = next;
            return next;
        }
    }
}

/// <summary>
/// 记录最近一次“已提交但尚未结束”的设备策略意图，供设备页刷新时覆盖核心旧快照。
/// 本类不做加锁：<see cref="CoreHostService"/> 用同一把锁保证 Record/TryGet/Settle 顺序。
/// </summary>
internal sealed class PeerPolicyIntentRegistry
{
    private readonly Dictionary<string, PeerPolicyIntent> _intents = new(StringComparer.Ordinal);
    private long _sequence;

    public int Count => _intents.Count;

    public void Clear() => _intents.Clear();

    public long Record(string peerId, bool? shareTo, bool? acceptFrom)
    {
        var sequence = ++_sequence;

        if (!shareTo.HasValue && !acceptFrom.HasValue)
        {
            return sequence;
        }

        if (!_intents.TryGetValue(peerId, out var intent))
        {
            intent = new PeerPolicyIntent();
            _intents.Add(peerId, intent);
        }

        if (shareTo.HasValue)
        {
            intent.ShareTo = shareTo;
            intent.ShareToSequence = sequence;
        }

        if (acceptFrom.HasValue)
        {
            intent.AcceptFrom = acceptFrom;
            intent.AcceptFromSequence = sequence;
        }

        return sequence;
    }

    public bool TryGet(string peerId, out bool? shareTo, out bool? acceptFrom)
    {
        if (_intents.TryGetValue(peerId, out var intent)
            && (intent.ShareTo.HasValue || intent.AcceptFrom.HasValue))
        {
            shareTo = intent.ShareTo;
            acceptFrom = intent.AcceptFrom;
            return true;
        }

        shareTo = null;
        acceptFrom = null;
        return false;
    }

    /// <summary>只清理仍属于该次写入的字段；用户之后更新的意图保持不变。</summary>
    public void Settle(string peerId, bool shareChanged, bool acceptChanged, long sequence)
    {
        if (!_intents.TryGetValue(peerId, out var intent))
        {
            return;
        }

        if (shareChanged && intent.ShareToSequence == sequence)
        {
            intent.ShareTo = null;
            intent.ShareToSequence = 0;
        }

        if (acceptChanged && intent.AcceptFromSequence == sequence)
        {
            intent.AcceptFrom = null;
            intent.AcceptFromSequence = 0;
        }

        if (!intent.ShareTo.HasValue && !intent.AcceptFrom.HasValue)
        {
            _intents.Remove(peerId);
        }
    }

    private sealed class PeerPolicyIntent
    {
        public bool? ShareTo;
        public bool? AcceptFrom;
        public long ShareToSequence;
        public long AcceptFromSequence;
    }
}
