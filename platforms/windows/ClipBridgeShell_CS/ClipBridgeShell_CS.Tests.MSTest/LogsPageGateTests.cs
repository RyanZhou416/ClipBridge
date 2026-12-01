using System;
using System.Collections.Generic;
using System.Threading.Tasks;

using ClipBridgeShell_CS.Services;
using ClipBridgeShell_CS.ViewModels;

using Microsoft.VisualStudio.TestTools.UnitTesting;

namespace ClipBridgeShell_CS.Tests.MSTest;

/// <summary>
/// 日志页可用性开关：缓存值必须与设置一致，变更只在值真的变化时广播一次。
/// 不构造页面/WinUI，只测同步缓存与设置同步契约。
/// </summary>
[TestClass]
public class LogsPageGateTests
{
    [TestMethod]
    public async Task Initialize_DefaultsToEnabled_WhenSettingMissing()
    {
        var settings = new InMemoryLocalSettingsService();
        var gate = new LogsPageGate(settings);
        var changes = new List<bool>();
        gate.Changed += (_, value) => changes.Add(value);

        await gate.InitializeAsync();

        Assert.IsTrue(gate.IsEnabled, "missing setting must default to enabled");
        Assert.AreEqual(0, changes.Count);
    }

    [TestMethod]
    public async Task Initialize_ReadsDisabledSetting()
    {
        var settings = new InMemoryLocalSettingsService();
        await settings.SaveSettingAsync(LogsPageGate.SettingKey, false);
        var gate = new LogsPageGate(settings);

        await gate.InitializeAsync();

        Assert.IsFalse(gate.IsEnabled);
    }

    [TestMethod]
    public async Task SetEnabled_RaisesChangedOnce_AndPersists()
    {
        var settings = new InMemoryLocalSettingsService();
        var gate = new LogsPageGate(settings);
        await gate.InitializeAsync();
        var changes = new List<bool>();
        gate.Changed += (_, value) => changes.Add(value);

        await gate.SetEnabledAsync(false);
        await gate.SetEnabledAsync(false);

        Assert.IsFalse(gate.IsEnabled);
        CollectionAssert.AreEqual(new[] { false }, changes.ToArray(), "same value must not raise a second change");
        Assert.AreEqual(false, await settings.ReadSettingAsync<bool?>(LogsPageGate.SettingKey));
    }

    [TestMethod]
    public async Task NavigationService_RejectsLogsPage_WhenGateDisabled()
    {
        var gate = new LogsPageGate(new InMemoryLocalSettingsService());
        await gate.SetEnabledAsync(false);
        var navigation = new NavigationService(new PageService(), gate);

        Assert.IsFalse(
            navigation.NavigateTo(typeof(LogsViewModel).FullName!),
            "disabled logs page must reject navigation before touching the frame");
    }

    [TestMethod]
    public async Task ExternalSettingChange_RefreshesCache()
    {
        var settings = new InMemoryLocalSettingsService();
        var gate = new LogsPageGate(settings);
        await gate.InitializeAsync();
        var changed = new TaskCompletionSource<bool>(TaskCreationOptions.RunContinuationsAsynchronously);
        gate.Changed += (_, value) => changed.TrySetResult(value);

        // 模拟设置页之外（例如重置/导入）对同一键的写入：门面必须跟随并广播。
        await settings.SaveSettingAsync(LogsPageGate.SettingKey, false);

        var observed = await changed.Task.WaitAsync(TimeSpan.FromSeconds(2));
        Assert.IsFalse(observed);
        Assert.IsFalse(gate.IsEnabled);
    }
}
