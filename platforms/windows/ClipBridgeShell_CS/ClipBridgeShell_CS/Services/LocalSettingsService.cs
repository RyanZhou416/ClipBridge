//platforms/windows/ClipBridgeShell_CS/ClipBridgeShell_CS/Services/LocalSettingsService.cs
using ClipBridgeShell_CS.Contracts.Services;
using ClipBridgeShell_CS.Core.Contracts.Services;
using ClipBridgeShell_CS.Core.Helpers;
using ClipBridgeShell_CS.Helpers;
using ClipBridgeShell_CS.Models;

using Microsoft.Extensions.Options;

using Windows.ApplicationModel;
using Windows.Storage;

namespace ClipBridgeShell_CS.Services;

/// <summary>
/// 本地设置存储。
/// </summary>
/// <remarks>
/// <list type="bullet">
/// <item>MSIX：沿用 <see cref="ApplicationData.Current"/> 的 LocalSettings（行为不变）；</item>
/// <item>默认（无便携 marker）：<c>%LOCALAPPDATA%\ClipBridgeShell_CS\ApplicationData\LocalSettings.json</c>
/// （路径仍由 <see cref="LocalSettingsOptions"/> 决定，老用户不迁移）；</item>
/// <item>便携（marker 生效）：<c>&lt;dataRoot&gt;\settings.json</c>，与 core 数据同根。</item>
/// </list>
/// 便携路径在首次读写时才解析：DI 构造发生在 app 启动早期，延迟解析可以保证与
/// <c>CoreConfigBuilder</c> 的进程内缓存看到同一份结果，也不会让构造期 IO 失败影响启动。
/// <para>
/// 线程模型：设置读取/保存最终都是同步磁盘（便携/default JSON 文件）或包状态访问
/// （MSIX LocalSettings），调用方通常是 WinUI UI 线程。所有落盘/包状态工作都排到线程池，
/// UI 线程只等待 <see cref="Task"/>；<see cref="SettingChanged"/> 在写入完成后、
/// 回到调用方上下文时触发，保持既有的回调语义。
/// </para>
/// <para>
/// 并发：首次初始化用单飞任务，多个并发首读只加载一次，避免“后完成者整体替换
/// <c>_settings</c> 而覆盖先写入的值”。保存用 <see cref="SemaphoreSlim"/> 串行化，
/// 并把字典快照交给后台线程写盘，避免后台序列化与前台修改并发。
/// </para>
/// </remarks>
public class LocalSettingsService : ILocalSettingsService
{
    private const string _defaultApplicationDataFolder = "ClipBridgeShell_CS/ApplicationData";
    private const string _defaultLocalSettingsFile = "LocalSettings.json";

    /// <summary>便携模式下设置文件名（固定，避免把默认路径的 LocalSettings.json 带进便携目录）。</summary>
    private const string _portableLocalSettingsFile = "settings.json";

    private readonly IFileService _fileService;
    private readonly LocalSettingsOptions _options;
    private readonly IDataRootProvider _dataRootProvider;

    private readonly string _localApplicationData = Environment.GetFolderPath(Environment.SpecialFolder.LocalApplicationData);
    private readonly string _applicationDataFolder;
    private readonly string _localsettingsFile;

    /// <summary>设置文件位置：首次读写时才解析并缓存（MSIX 不经过这里）。</summary>
    private readonly Lazy<(string Folder, string FileName)> _storageLocation;

    private IDictionary<string, object> _settings;

    /// <summary>保护 <see cref="_initializeTask"/> 的赋值与失败重试判定。</summary>
    private readonly object _initializeGate = new();

    /// <summary>保护 <see cref="_settings"/> 的字典读写。</summary>
    private readonly object _settingsGate = new();

    /// <summary>
    /// 串行化保存：同一时刻只允许一次“更新内存 + 序列化 + 写盘”，
    /// 否则后台序列化会与下一次修改共享同一个字典。
    /// </summary>
    private readonly SemaphoreSlim _saveGate = new(1, 1);

    /// <summary>首次初始化任务（单飞）；失败/取消后允许下次调用重试。</summary>
    private Task? _initializeTask;

    public event EventHandler<string>? SettingChanged;

    public LocalSettingsService(
        IFileService fileService,
        IOptions<LocalSettingsOptions> options,
        IDataRootProvider dataRootProvider)
    {
        _fileService = fileService;
        _options = options.Value;
        _dataRootProvider = dataRootProvider;

        _applicationDataFolder = Path.Combine(_localApplicationData, _options.ApplicationDataFolder ?? _defaultApplicationDataFolder);
        _localsettingsFile = _options.LocalSettingsFile ?? _defaultLocalSettingsFile;

        _storageLocation = new Lazy<(string Folder, string FileName)>(
            ResolveStorageLocation,
            LazyThreadSafetyMode.ExecutionAndPublication);

        _settings = new Dictionary<string, object>();
    }

    /// <summary>
    /// 解析设置文件位置：
    /// 便携模式 → <c>&lt;dataRoot&gt;\settings.json</c>；否则保持原有
    /// <c>%LOCALAPPDATA%\&lt;ApplicationDataFolder&gt;\&lt;LocalSettingsFile&gt;</c>。
    /// </summary>
    private (string Folder, string FileName) ResolveStorageLocation()
    {
        var dataRoot = _dataRootProvider.Current;
        if (dataRoot.IsPortable)
        {
            return (dataRoot.Root, _portableLocalSettingsFile);
        }

        return (_applicationDataFolder, _localsettingsFile);
    }

    /// <summary>
    /// 首次初始化（单飞）：并发首读共享同一个加载任务，避免两次加载互相覆盖内存字典。
    /// 加载失败后不缓存失败任务，下一次读取会重试（与旧实现一致）。
    /// </summary>
    private Task InitializeAsync()
    {
        lock (_initializeGate)
        {
            var task = _initializeTask;
            if (task is null || task.IsFaulted || task.IsCanceled)
            {
                task = LoadSettingsAsync();
                _initializeTask = task;
            }

            return task;
        }
    }

    private async Task LoadSettingsAsync()
    {
        var loaded = await Task.Run(() =>
        {
            // _storageLocation.Value 首次解析可能探测数据根目录（便携 marker/可写性），
            // 同样是磁盘工作，和读取一起放到线程池。
            var (folder, fileName) = _storageLocation.Value;
            return _fileService.Read<IDictionary<string, object>>(folder, fileName);
        });

        lock (_settingsGate)
        {
            _settings = loaded ?? new Dictionary<string, object>();
        }
    }

    public async Task<T?> ReadSettingAsync<T>(string key)
    {
        if (RuntimeHelper.IsMSIX)
        {
            // ApplicationData / ApplicationDataContainer 在 WinRT 元数据里是 Agile
            // （Windows.Storage.winmd: MarshalingBehavior=Agile）；读取仍可能同步访问包状态/磁盘，
            // 因此放到线程池，UI 线程只 await。
            var (found, json) = await Task.Run(() =>
            {
                if (!ApplicationData.Current.LocalSettings.Values.TryGetValue(key, out var obj))
                {
                    return (Found: false, Json: (string?)null);
                }

                // 保持旧实现的显式 (string) 转换：非字符串值仍会抛 InvalidCastException。
                return (Found: true, Json: (string?)obj);
            });

            return found ? await Json.ToObjectAsync<T>(json!) : default;
        }

        await InitializeAsync();

        string? storedJson = null;
        var keyFound = false;
        lock (_settingsGate)
        {
            if (_settings.TryGetValue(key, out var obj))
            {
                storedJson = (string)obj;
                keyFound = true;
            }
        }

        return keyFound ? await Json.ToObjectAsync<T>(storedJson!) : default;
    }

    internal async Task ClearPackagedSettingsAsync()
    {
        if (!RuntimeHelper.IsMSIX)
        {
            return;
        }

        await _saveGate.WaitAsync().ConfigureAwait(false);
        try
        {
            await Task.Run(() => ApplicationData.Current.LocalSettings.Values.Clear()).ConfigureAwait(false);
        }
        finally
        {
            _saveGate.Release();
        }
    }

    public async Task SaveSettingAsync<T>(string key, T value)
    {
        // 所有保存串行化：MSIX 的 LocalSettings 底层容器不是并发写安全的；
        // 便携/default 的文件写入还要求后台序列化时不会与下一次内存修改共享同一个字典。
        await _saveGate.WaitAsync();
        try
        {
            if (RuntimeHelper.IsMSIX)
            {
                // JSON 序列化本身在 Json.StringifyAsync 里已排到线程池；LocalSettings 的写入
                // 同样可能触发包状态落盘，必须在后台执行。
                var json = await Json.StringifyAsync(value!);
                await Task.Run(() => ApplicationData.Current.LocalSettings.Values[key] = json);
            }
            else
            {
                await InitializeAsync();
                var json = await Json.StringifyAsync(value!);

                Dictionary<string, object> snapshot;
                lock (_settingsGate)
                {
                    _settings[key] = json;
                    snapshot = new Dictionary<string, object>(_settings);
                }

                await Task.Run(() =>
                {
                    var (folder, fileName) = _storageLocation.Value;
                    _fileService.Save(folder, fileName, snapshot);
                });
            }
        }
        finally
        {
            _saveGate.Release();
        }

        SettingChanged?.Invoke(this, key);
    }
}
