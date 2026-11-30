using ClipBridgeShell_CS.Core.Services;
using ClipBridgeShell_CS.Credentials;
using ClipBridgeShell_CS.Models;
using ClipBridgeShell_CS.Services;

using Microsoft.Extensions.Options;

namespace ClipBridgeShell_CS.Tests.MSTest;

/// <summary>
/// 便携模式的用户信息落盘位置：设置 → &lt;dataRoot&gt;\settings.json；
/// 凭据存储选择 → 仅 Portable 用 DPAPI 文件，默认/回退仍用 PasswordVault。
/// </summary>
[TestClass]
public class PortableUserDataTests
{
    private string _dataRoot = null!;
    private string _legacyFolder = null!;

    [TestInitialize]
    public void Setup()
    {
        var baseDir = Path.Combine(
            Path.GetTempPath(),
            "ClipBridgeShell_CS.Tests",
            "PortableUserDataTests",
            Guid.NewGuid().ToString("N"));
        _dataRoot = Path.Combine(baseDir, "portable-data");
        _legacyFolder = Path.Combine(baseDir, "legacy-appdata");
        Directory.CreateDirectory(_dataRoot);
    }

    [TestCleanup]
    public void Cleanup()
    {
        try
        {
            var parent = Path.GetDirectoryName(_dataRoot);
            if (parent != null && Directory.Exists(parent))
            {
                Directory.Delete(parent, recursive: true);
            }
        }
        catch
        {
            // 测试清理尽力而为。
        }
    }

    [TestMethod]
    public async Task PortableMode_SettingsGoToDataRootSettingsJson()
    {
        var service = CreateSettingsService(new StubDataRootProvider(StubDataRootProvider.Portable(_dataRoot)));

        await service.SaveSettingAsync("Account_Username", "portable-user");

        var portableSettings = Path.Combine(_dataRoot, "settings.json");
        Assert.IsTrue(File.Exists(portableSettings), "portable settings must be <dataRoot>\\settings.json");
        Assert.IsFalse(
            File.Exists(Path.Combine(_legacyFolder, "LocalSettings.json")),
            "portable mode must not write the legacy LocalAppData settings file");

        // 同一服务读回，确认 roundtrip。
        Assert.AreEqual("portable-user", await service.ReadSettingAsync<string>("Account_Username"));

        // 文件格式与旧 LocalSettings.json 一致（JSON 字典），便于迁移排查。
        var json = await File.ReadAllTextAsync(portableSettings);
        StringAssert.Contains(json, "Account_Username");
    }

    [TestMethod]
    public async Task DefaultMode_KeepsLegacySettingsLocation()
    {
        var service = CreateSettingsService(new StubDataRootProvider(StubDataRootProvider.Default(Path.Combine(_legacyFolder, "ClipBridge"))));

        await service.SaveSettingAsync("Account_Username", "legacy-user");

        var legacySettings = Path.Combine(_legacyFolder, "LocalSettings.json");
        Assert.IsTrue(File.Exists(legacySettings), "default mode must keep the legacy LocalSettings.json path");
        Assert.IsFalse(File.Exists(Path.Combine(_dataRoot, "settings.json")));
        Assert.AreEqual("legacy-user", await service.ReadSettingAsync<string>("Account_Username"));
    }

    [TestMethod]
    public void CredentialStoreSelection_OnlyPortableUsesDpapiFile()
    {
        var portable = CredentialStoreSelector.Create(StubDataRootProvider.Portable(_dataRoot));
        Assert.IsInstanceOfType(portable, typeof(DpapiFileCredentialStore));
        Assert.AreEqual(Path.Combine(_dataRoot, "credentials.bin"), ((DpapiFileCredentialStore)portable).FilePath);

        var defaultMode = CredentialStoreSelector.Create(StubDataRootProvider.Default(_legacyFolder));
        Assert.IsInstanceOfType(defaultMode, typeof(PasswordVaultCredentialStore));

        // marker 存在但便携目录不可写 → 解析器整体回退为 LocalAppData：凭据也必须留在 PasswordVault，
        // 不能写到一个用户以为是便携目录、实际不可用的位置。
        var fallback = CredentialStoreSelector.Create(
            StubDataRootProvider.Default(_legacyFolder, "portable data dir is not writable"));
        Assert.IsInstanceOfType(fallback, typeof(PasswordVaultCredentialStore));
    }

    [TestMethod]
    public async Task LazyCredentialStore_ConstructionDoesNotResolveDataRoot_AndFirstUseResolvesOffCallerThread()
    {
        var provider = new RecordingDataRootProvider(StubDataRootProvider.Portable(_dataRoot));
        var store = new LazyCredentialStore(provider);

        Assert.AreEqual(0, provider.ReadCount, "DI-time construction must not touch IDataRootProvider.Current.");
        Assert.AreEqual("deferred", store.Kind, "Kind must not force lazy resolution.");

        var result = await store.ReadAsync();

        Assert.AreEqual(1, provider.ReadCount);
        Assert.IsTrue(provider.LastReadWasOnThreadPool, "data-root probe must run off the caller (UI) thread.");
        Assert.IsFalse(result.Found);
        Assert.AreEqual("dpapi-file", store.Kind, "resolved store kind should be visible for diagnostics.");

        await store.ReadAsync();
        Assert.AreEqual(1, provider.ReadCount, "data root must be resolved once and the selected store reused.");
    }

    [TestMethod]
    public async Task LazyCredentialStore_DelegatesSaveAndReadToSelectedPortableStore()
    {
        var provider = new RecordingDataRootProvider(StubDataRootProvider.Portable(_dataRoot));
        var store = new LazyCredentialStore(provider);

        await store.SaveAsync("portable-user", "S3cret-Passw0rd!");
        var result = await store.ReadAsync();

        Assert.AreEqual(1, provider.ReadCount);
        Assert.IsTrue(result.Found);
        Assert.IsTrue(result.PasswordAvailable);
        Assert.AreEqual("portable-user", result.Username);
        Assert.AreEqual("S3cret-Passw0rd!", result.Password);
        Assert.IsTrue(File.Exists(Path.Combine(_dataRoot, "credentials.bin")));
    }

    [TestMethod]
    public async Task LazyCredentialStore_DataRootResolutionFailure_SurfacesToFailClosedCallers()
    {
        // 解析失败必须让 Task 失败（由 AccountService 按 fail-closed 处理），不能静默回退到
        // “未配置/首次运行”，也不能假装凭据可用。
        var store = new LazyCredentialStore(new ThrowingDataRootProvider());

        await Assert.ThrowsExactlyAsync<InvalidOperationException>(() => store.ReadAsync());
    }

    [TestMethod]
    public async Task PortableSettings_ReadBeforeWrite_ReturnsDefaultWithoutCreatingLegacyFile()
    {
        var service = CreateSettingsService(new StubDataRootProvider(StubDataRootProvider.Portable(_dataRoot)));

        var value = await service.ReadSettingAsync<string>("DoesNotExist");

        Assert.IsNull(value);
        Assert.IsFalse(Directory.Exists(_legacyFolder), "reading settings must not create the legacy folder");
    }

    [TestMethod]
    public async Task ConcurrentSaves_AreSerializedAndPersistAllKeys()
    {
        // 启动期/设置页会多个保存并行（且每个保存都在线程池写盘）。写入必须串行化，
        // 否则后台序列化会与下一次内存修改共享同一个字典，导致丢键或 JSON 写坏。
        var provider = new StubDataRootProvider(StubDataRootProvider.Portable(_dataRoot));
        var service = CreateSettingsService(provider);

        await Task.WhenAll(Enumerable.Range(0, 24)
            .Select(i => service.SaveSettingAsync($"Concurrent_{i}", i)));

        var reloaded = CreateSettingsService(provider);
        for (var i = 0; i < 24; i++)
        {
            Assert.AreEqual(i, await reloaded.ReadSettingAsync<int>($"Concurrent_{i}"));
        }
    }

    private LocalSettingsService CreateSettingsService(IDataRootProvider dataRootProvider)
    {
        var options = Options.Create(new LocalSettingsOptions
        {
            ApplicationDataFolder = _legacyFolder,
            LocalSettingsFile = "LocalSettings.json",
        });

        return new LocalSettingsService(new FileService(), options, dataRootProvider);
    }

    /// <summary>
    /// 记录 <see cref="IDataRootProvider.Current"/> 的读取次数与读取线程，
    /// 用来验证 DI 构造不解析数据根、首次凭据操作才在后台解析。
    /// </summary>
    private sealed class RecordingDataRootProvider : IDataRootProvider
    {
        private readonly DataRootResolution _resolution;

        public RecordingDataRootProvider(DataRootResolution resolution) => _resolution = resolution;

        public int ReadCount
        {
            get; private set;
        }

        public bool LastReadWasOnThreadPool
        {
            get; private set;
        }

        public DataRootResolution Current
        {
            get
            {
                ReadCount++;
                LastReadWasOnThreadPool = Thread.CurrentThread.IsThreadPoolThread;
                return _resolution;
            }
        }
    }
}
