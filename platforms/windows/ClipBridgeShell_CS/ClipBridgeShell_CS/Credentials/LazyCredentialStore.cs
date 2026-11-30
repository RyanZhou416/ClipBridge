using ClipBridgeShell_CS.Core.Services;
using ClipBridgeShell_CS.Services;

namespace ClipBridgeShell_CS.Credentials;

/// <summary>
/// 延迟解析数据根的凭据存储适配器。
/// </summary>
/// <remarks>
/// <para>
/// DI 解析 <see cref="ICredentialStore"/> 时不能读取 <see cref="IDataRootProvider.Current"/>：
/// 便携模式下首次解析会检查 marker 并做真实的“创建/删除探测文件”可写性检查，属于同步磁盘 IO；
/// 它发生在 WinUI UI 线程的 DI 构造里时会挡住启动。本适配器把
/// “解析数据根 + 按 <see cref="CredentialStoreSelector.Create"/> 选择具体存储”推迟到第一次
/// 凭据操作，并通过 <see cref="Task.Run(Action)"/> 在线程池执行，之后复用同一个存储实例。
/// </para>
/// <para>
/// 具体存储的选择规则没有复制：“便携 → DPAPI 文件，否则 PasswordVault”仍只由
/// <see cref="CredentialStoreSelector.Create(DataRootResolution)"/> 决定；读取失败/写失败的
/// 语义也完全由具体存储与 <see cref="Services.AccountService"/> 保持（fail-closed 不变）。
/// </para>
/// </remarks>
public sealed class LazyCredentialStore : ICredentialStore
{
    private readonly IDataRootProvider _dataRootProvider;
    private readonly Lazy<Task<ICredentialStore>> _storeFactory;

    public LazyCredentialStore(IDataRootProvider dataRootProvider)
    {
        _dataRootProvider = dataRootProvider ?? throw new ArgumentNullException(nameof(dataRootProvider));
        _storeFactory = new Lazy<Task<ICredentialStore>>(
            CreateStoreAsync,
            LazyThreadSafetyMode.ExecutionAndPublication);
    }

    /// <summary>
    /// 诊断标识。尚未创建具体存储时只返回 <c>"deferred"</c>，绝不触发数据根解析（不能阻塞）；
    /// 已创建后返回具体存储的 Kind。
    /// </summary>
    public string Kind
        => _storeFactory.IsValueCreated && _storeFactory.Value.IsCompletedSuccessfully
            ? _storeFactory.Value.Result.Kind
            : "deferred";

    public async Task<CredentialReadResult> ReadAsync()
    {
        var store = await GetStoreAsync();
        return await store.ReadAsync();
    }

    public async Task SaveAsync(string username, string password)
    {
        var store = await GetStoreAsync();
        await store.SaveAsync(username, password);
    }

    public async Task ClearAsync()
    {
        var store = await GetStoreAsync();
        await store.ClearAsync();
    }

    private Task<ICredentialStore> GetStoreAsync() => _storeFactory.Value;

    private Task<ICredentialStore> CreateStoreAsync()
        => Task.Run(() => CredentialStoreSelector.Create(_dataRootProvider.Current));
}
