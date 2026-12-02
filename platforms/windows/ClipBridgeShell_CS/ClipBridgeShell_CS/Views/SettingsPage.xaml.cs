using ClipBridgeShell_CS.Contracts.Services;
using ClipBridgeShell_CS.Core.Models;
using ClipBridgeShell_CS.Core.Services;
using ClipBridgeShell_CS.ViewModels;
using Microsoft.UI.Xaml;
using Microsoft.UI.Xaml.Controls;
using Microsoft.UI.Xaml.Navigation;
using Windows.Graphics.Imaging;
using Windows.Storage;
using Windows.Storage.Pickers;
using Windows.System;
using WinUI3Localizer;

namespace ClipBridgeShell_CS.Views;

public sealed partial class SettingsPage : Page
{
    public SettingsViewModel ViewModel
    {
        get;
    }

    public SettingsPage()
    {
        ViewModel = App.GetService<SettingsViewModel>();
        InitializeComponent();

        // 设置页控件多、首次布局约 180-200 ms；页面实例由 Frame 缓存，
        // 再次进入只跑 OnNavigatedTo 的数据刷新，不再重新膨胀 XAML。
        NavigationCacheMode = Microsoft.UI.Xaml.Navigation.NavigationCacheMode.Required;

        ViewModel.PropertyChanged += ViewModel_PropertyChanged;
        ViewModel.StartupChangeCompleted += OnStartupChangeCompleted;

        // 18 个 SettingsCard 一次性布局约 135 ms，是首次进入设置页的主要卡顿。
        // 首帧只布局第一组；其余组在后续帧逐个展开（内容与顺序不变，只是把一次大布局
        // 拆到几帧里）。页面被 Frame 缓存，第二次进入时全部已展开，直接跳过。
        _deferredGroups = new[]
        {
            SettingsGroupGeneral,
            SettingsGroupPerformance,
            SettingsGroupClip,
            SettingsGroupDatabase,
            SettingsGroupDebugging,
            SettingsGroupAbout,
        };

        Loaded += OnPageLoaded;
    }

    private readonly StackPanel[] _deferredGroups;
    private int _deferredGroupIndex;

    private void OnPageLoaded(object sender, RoutedEventArgs e)
    {
        if (_deferredGroupIndex >= _deferredGroups.Length) return;

        // Low 优先级：让首帧先提交，再逐帧展开剩余组。
        DispatcherQueue.TryEnqueue(Microsoft.UI.Dispatching.DispatcherQueuePriority.Low, LoadNextGroup);
    }

    private void LoadNextGroup()
    {
        if (_deferredGroupIndex >= _deferredGroups.Length) return;

        _deferredGroups[_deferredGroupIndex].Visibility = Visibility.Visible;
        _deferredGroupIndex++;

        if (_deferredGroupIndex < _deferredGroups.Length)
        {
            DispatcherQueue.TryEnqueue(Microsoft.UI.Dispatching.DispatcherQueuePriority.Low, LoadNextGroup);
        }
    }

    private async void OnStartupChangeCompleted(bool success, string message)
    {
        var loc = Localizer.Get();
        var dialog = new ContentDialog
        {
            Title = success
                ? GetLocalized(loc, "Settings_Startup_Dialog_SuccessTitle", "Success")
                : GetLocalized(loc, "Settings_Startup_Dialog_FailTitle", "Failed"),
            Content = message,
            PrimaryButtonText = "OK",
            XamlRoot = Content.XamlRoot,
        };
        await dialog.ShowAsync();
    }

    private static string GetLocalized(ILocalizer loc, string key, string fallback)
    {
        var val = loc.GetLocalizedString(key);
        return string.IsNullOrEmpty(val) || val == key ? fallback : val;
    }

    // 每次进入页面时初始化数据
    protected async override void OnNavigatedTo(NavigationEventArgs e)
    {
        base.OnNavigatedTo(e);
        await ViewModel.InitializeAsync();

        // 初始化核心开关状态
        var coreHost = App.GetService<ICoreHostService>();
        CoreToggleSwitch.IsOn = coreHost.State == CoreState.Ready;

        // 订阅状态变化
        coreHost.StateChanged += OnCoreStateChanged;
    }

    protected override void OnNavigatedFrom(NavigationEventArgs e)
    {
        base.OnNavigatedFrom(e);
        // 取消订阅
        var coreHost = App.GetService<ICoreHostService>();
        coreHost.StateChanged -= OnCoreStateChanged;
    }

    private void OnCoreStateChanged(CoreState state)
    {
        // 在UI线程更新开关状态
        App.MainWindow?.DispatcherQueue.TryEnqueue(() =>
        {
            // Loading/ShuttingDown 是过渡态：此时把 IsOn 改成 false 会触发 Toggled，
            // 从而在初始化仍在进行时又发起 Shutdown（反向竞争）。等稳定态再同步开关。
            if (state is CoreState.Loading or CoreState.ShuttingDown)
            {
                return;
            }

            CoreToggleSwitch.IsOn = state == CoreState.Ready;
        });
    }

    private async void CoreToggleSwitch_Toggled(object sender, RoutedEventArgs e)
    {
        var toggleSwitch = sender as ToggleSwitch;
        if (toggleSwitch == null) return;

        var coreHost = App.GetService<ICoreHostService>();

        if (toggleSwitch.IsOn)
        {
            // 开启核心
            if (coreHost.State != CoreState.Ready)
            {
                try
                {
                    await coreHost.InitializeAsync();
                }
                catch (Exception ex)
                {
                    var err = new ContentDialog
                    {
                        Title = "错误",
                        Content = $"启动核心失败: {ex.Message}",
                        PrimaryButtonText = "OK",
                        XamlRoot = this.Content.XamlRoot
                    };
                    await err.ShowAsync();
                    // 恢复开关状态
                    toggleSwitch.IsOn = false;
                }
            }
        }
        else
        {
            // 关闭核心
            if (coreHost.State != CoreState.NotLoaded)
            {
                try
                {
                    await coreHost.ShutdownAsync();
                }
                catch (Exception ex)
                {
                    var err = new ContentDialog
                    {
                        Title = "错误",
                        Content = $"关闭核心失败: {ex.Message}",
                        PrimaryButtonText = "OK",
                        XamlRoot = this.Content.XamlRoot
                    };
                    await err.ShowAsync();
                    // 恢复开关状态
                    toggleSwitch.IsOn = true;
                }
            }
        }
    }

    private void ViewModel_PropertyChanged(object? sender, System.ComponentModel.PropertyChangedEventArgs e)
    {
        // 当语言改变时，刷新那些无法直接绑定的 UI 元素（如标题栏）
        if (e.PropertyName == nameof(ViewModel.CurrentLanguage))
        {
            UpdateAppTitle();
        }
    }

    private void UpdateAppTitle()
    {
        var loc = Localizer.Get();

        // 刷新主窗口标题
        if (App.MainWindow is not null)
            App.MainWindow.Title = loc.GetLocalizedString("AppDisplayName");

        // 刷新自定义标题栏控件
        if (App.AppTitlebar is TextBlock tb)
            tb.Text = loc.GetLocalizedString("AppDisplayName");

        // 刷新导航栏设置项文本
        if (App.SettingsNavItem is NavigationViewItem settings)
        {
            settings.Content = loc.GetLocalizedString("Shell_Settings");
        }
    }

    // 打开本地文件夹
    private async void ShowLocalFolder_Click(object sender, RoutedEventArgs e)
    {
        string path;
        if (ClipBridgeShell_CS.Helpers.RuntimeHelper.IsMSIX)
        {
            path = Windows.Storage.ApplicationData.Current.LocalFolder.Path;
        }
        else
        {
            // 与 core 使用同一个解析器：便携模式下这里显示的必须是 <exeDir>\data。
            path = CoreConfigBuilder.ResolveDataRoot("ClipBridge");
        }

        var dlg = new ContentDialog
        {
            Title = "LocalFolder",
            Content = path,
            PrimaryButtonText = "OK",
            XamlRoot = this.Content.XamlRoot
        };
        await dlg.ShowAsync();
    }

    // 重置按钮点击
    private async void ResetSettings_Click(object sender, RoutedEventArgs e)
    {
        var loc = Localizer.Get();

        // 1. 弹出确认框
        var dlg = new ContentDialog
        {
            Title = loc.GetLocalizedString("Settings_ResetConfirm_Title"),
            Content = loc.GetLocalizedString("Settings_ResetConfirm_Content"),
            PrimaryButtonText = loc.GetLocalizedString("Settings_ResetConfirm_Primary"),
            CloseButtonText = loc.GetLocalizedString("Settings_ResetConfirm_Secondary"),
            XamlRoot = this.Content.XamlRoot
        };

        var result = await dlg.ShowAsync();
        if (result != ContentDialogResult.Primary)
            return;

        // 2. 确认后调用 VM 的重置逻辑
        ViewModel.ResetSettingsCommand.Execute(null);

        // 3. 提示成功
        var done = new ContentDialog
        {
            Title = loc.GetLocalizedString("Settings_ResetDone"),
            PrimaryButtonText = "OK",
            XamlRoot = this.Content.XamlRoot
        };
        await done.ShowAsync();
    }

    private async void DeleteCloudDb_Click(object sender, RoutedEventArgs e)
    {
        var loc = Localizer.Get();

        var confirm = new ContentDialog
        {
            Title = loc.GetLocalizedString("Settings_DeleteCloudDbConfirm_Title"),
            Content = loc.GetLocalizedString("Settings_DeleteCloudDbConfirm_Content"),
            PrimaryButtonText = loc.GetLocalizedString("Settings_DeleteCloudDbConfirm_Primary"),
            CloseButtonText = loc.GetLocalizedString("Settings_DeleteCloudDbConfirm_Secondary"),
            XamlRoot = this.Content.XamlRoot
        };

        var result = await confirm.ShowAsync();
        if (result != ContentDialogResult.Primary)
            return;

        try
        {
            var coreHost = App.GetService<ICoreHostService>();
            if (coreHost.State != CoreState.Ready)
            {
                var err = new ContentDialog
                {
                    Title = "错误",
                    Content = "核心未就绪，无法清空数据库",
                    PrimaryButtonText = "OK",
                    XamlRoot = this.Content.XamlRoot
                };
                await err.ShowAsync();
                return;
            }

            // 使用 Core Bridge 清空数据库
            if (!await coreHost.ClearCoreDbAsync())
            {
                var err = new ContentDialog
                {
                    Title = "错误",
                    Content = "无法获取核心句柄",
                    PrimaryButtonText = "OK",
                    XamlRoot = this.Content.XamlRoot
                };
                await err.ShowAsync();
                return;
            }

            var done = new ContentDialog
            {
                Title = loc.GetLocalizedString("Settings_DeleteCloudDbDone"),
                PrimaryButtonText = "OK",
                XamlRoot = this.Content.XamlRoot
            };
            await done.ShowAsync();
        }
        catch (Exception ex)
        {
            var err = new ContentDialog
            {
                Title = loc.GetLocalizedString("Settings_DeleteCloudDbFailed"),
                Content = ex.Message,
                PrimaryButtonText = "OK",
                XamlRoot = this.Content.XamlRoot
            };
            await err.ShowAsync();
        }
    }

    private async void DeleteCache_Click(object sender, RoutedEventArgs e)
    {
        var loc = Localizer.Get();

        var confirm = new ContentDialog
        {
            Title = loc.GetLocalizedString("Settings_DeleteCacheConfirm_Title"),
            Content = loc.GetLocalizedString("Settings_DeleteCacheConfirm_Content"),
            PrimaryButtonText = loc.GetLocalizedString("Settings_DeleteCacheConfirm_Primary"),
            CloseButtonText = loc.GetLocalizedString("Settings_DeleteCacheConfirm_Secondary"),
            XamlRoot = this.Content.XamlRoot
        };

        var result = await confirm.ShowAsync();
        if (result != ContentDialogResult.Primary)
            return;

        try
        {
            var coreHost = App.GetService<ICoreHostService>();
            if (coreHost.State != CoreState.Ready)
            {
                var err = new ContentDialog
                {
                    Title = "错误",
                    Content = "核心未就绪，无法清空缓存",
                    PrimaryButtonText = "OK",
                    XamlRoot = this.Content.XamlRoot
                };
                await err.ShowAsync();
                return;
            }

            // 使用 Core Bridge 清空缓存
            if (!await coreHost.ClearCacheAsync())
            {
                var err = new ContentDialog
                {
                    Title = "错误",
                    Content = "无法获取核心句柄",
                    PrimaryButtonText = "OK",
                    XamlRoot = this.Content.XamlRoot
                };
                await err.ShowAsync();
                return;
            }

            var done = new ContentDialog
            {
                Title = loc.GetLocalizedString("Settings_DeleteCacheDone"),
                PrimaryButtonText = "OK",
                XamlRoot = this.Content.XamlRoot
            };
            await done.ShowAsync();
        }
        catch (Exception ex)
        {
            var err = new ContentDialog
            {
                Title = loc.GetLocalizedString("Settings_DeleteCacheFailed"),
                Content = ex.Message,
                PrimaryButtonText = "OK",
                XamlRoot = this.Content.XamlRoot
            };
            await err.ShowAsync();
        }
    }

    /// <summary>
    /// 导出一次性备份（单向导出，没有恢复入口）。成功对话框展示目标目录与各部分尺寸。
    /// </summary>
    private async void ExportBackup_Click(object sender, RoutedEventArgs e)
    {
        var loc = Localizer.Get();
        var coreHost = App.GetService<ICoreHostService>();

        if (coreHost.State != CoreState.Ready)
        {
            var notReady = new ContentDialog
            {
                Title = loc.GetLocalizedString("Settings_ExportBackupFailed"),
                Content = loc.GetLocalizedString("Settings_ExportBackupCoreNotReady"),
                PrimaryButtonText = "OK",
                XamlRoot = this.Content.XamlRoot
            };
            await notReady.ShowAsync();
            return;
        }

        // 在选目录 + 导出期间禁用按钮，避免重复点击打开多个 picker / 并发导出。
        ExportBackupButton.IsEnabled = false;
        try
        {
            // WinUI 3 的 FolderPicker 必须先绑定窗口句柄，否则抛出 COMException。
            var picker = new FolderPicker();
            var windowHandle = WinRT.Interop.WindowNative.GetWindowHandle(App.MainWindow);
            WinRT.Interop.InitializeWithWindow.Initialize(picker, windowHandle);
            picker.SuggestedStartLocation = PickerLocationId.DocumentsLibrary;
            picker.FileTypeFilter.Add("*");

            var folder = await picker.PickSingleFolderAsync();
            if (folder is null)
            {
                return; // 用户取消
            }

            var includeContent = ExportBackupIncludeContent.IsChecked == true;
            ExportBackupProgress.Visibility = Visibility.Visible;
            ExportBackupProgress.IsActive = true;

            var info = await coreHost.ExportBackupAsync(folder.Path, includeContent);
            var done = new ContentDialog
            {
                Title = loc.GetLocalizedString("Settings_ExportBackupDone_Title"),
                Content = string.Format(
                    loc.GetLocalizedString("Settings_ExportBackupDone_Content"),
                    info.Dest,
                    info.CoreDbBytes,
                    info.LogsDbBytes,
                    info.ContentBytes,
                    info.Items,
                    info.History),
                PrimaryButtonText = "OK",
                XamlRoot = this.Content.XamlRoot
            };
            await done.ShowAsync();
        }
        catch (Exception ex)
        {
            var err = new ContentDialog
            {
                Title = loc.GetLocalizedString("Settings_ExportBackupFailed"),
                Content = ex.Message,
                PrimaryButtonText = "OK",
                XamlRoot = this.Content.XamlRoot
            };
            await err.ShowAsync();
        }
        finally
        {
            ExportBackupProgress.IsActive = false;
            ExportBackupProgress.Visibility = Visibility.Collapsed;
            ExportBackupButton.IsEnabled = true;
        }
    }

    /// <summary>
    /// 从备份覆盖式恢复（F3：`cb_restore_backup` 的 pre-init 入口）。
    ///
    /// <para>流程：选备份目录 → 明确提示“将覆盖当前数据并重启核心” → 由
    /// <see cref="ICoreHostService.RestoreBackupAsync"/> 关闭 Core、执行原子替换、再重新
    /// init → 成功/失败都有明确提示。恢复失败时原数据保持不变（Core 侧是先复制到
    /// `*.restore-partial` 再 rename，失败零改动）。</para>
    /// </summary>
    private async void RestoreBackup_Click(object sender, RoutedEventArgs e)
    {
        var loc = Localizer.Get();
        var coreHost = App.GetService<ICoreHostService>();

        // 1) 选备份目录（必须在确认之前：用户可能只是误点）。
        RestoreBackupButton.IsEnabled = false;
        try
        {
            var picker = new FolderPicker();
            var windowHandle = WinRT.Interop.WindowNative.GetWindowHandle(App.MainWindow);
            WinRT.Interop.InitializeWithWindow.Initialize(picker, windowHandle);
            picker.SuggestedStartLocation = PickerLocationId.DocumentsLibrary;
            picker.FileTypeFilter.Add("*");

            var folder = await picker.PickSingleFolderAsync();
            if (folder is null)
            {
                return; // 用户取消
            }

            // 2) 覆盖式操作必须二次确认（默认按钮是“取消”，避免手滑确认）。
            var confirm = new ContentDialog
            {
                Title = loc.GetLocalizedString("Settings_RestoreBackupConfirm_Title"),
                Content = string.Format(
                    loc.GetLocalizedString("Settings_RestoreBackupConfirm_Content"),
                    folder.Path),
                PrimaryButtonText = loc.GetLocalizedString("Settings_RestoreBackupConfirm_Primary"),
                CloseButtonText = loc.GetLocalizedString("Settings_RestoreBackupConfirm_Secondary"),
                DefaultButton = ContentDialogButton.Close,
                XamlRoot = this.Content.XamlRoot
            };

            if (await confirm.ShowAsync() != ContentDialogResult.Primary)
            {
                return;
            }

            // 3) 关 Core → 恢复 → 重新 init（实现内部串行，UI 只等待）。
            RestoreBackupProgress.Visibility = Visibility.Visible;
            RestoreBackupProgress.IsActive = true;

            var info = await coreHost.RestoreBackupAsync(folder.Path);

            var done = new ContentDialog
            {
                Title = loc.GetLocalizedString("Settings_RestoreBackupDone_Title"),
                Content = string.Format(
                    loc.GetLocalizedString("Settings_RestoreBackupDone_Content"),
                    info.DataDir,
                    info.CoreDbBytes,
                    info.LogsDbBytes,
                    info.ContentBytes,
                    info.ReplacedExisting
                        ? loc.GetLocalizedString("Settings_RestoreBackupDone_Replaced")
                        : loc.GetLocalizedString("Settings_RestoreBackupDone_Fresh")),
                PrimaryButtonText = "OK",
                XamlRoot = this.Content.XamlRoot
            };
            await done.ShowAsync();
        }
        catch (Exception ex)
        {
            // 失败也要说清“原数据还在”：恢复函数的原子性是这条承诺的依据。
            var err = new ContentDialog
            {
                Title = loc.GetLocalizedString("Settings_RestoreBackupFailed"),
                Content = string.Format(
                    loc.GetLocalizedString("Settings_RestoreBackupFailed_Content"),
                    ex.Message),
                PrimaryButtonText = "OK",
                XamlRoot = this.Content.XamlRoot
            };
            await err.ShowAsync();
        }
        finally
        {
            RestoreBackupProgress.IsActive = false;
            RestoreBackupProgress.Visibility = Visibility.Collapsed;
            RestoreBackupButton.IsEnabled = true;
        }
    }

    private async void ClearLocalCert_Click(object sender, RoutedEventArgs e)
    {
        var loc = Localizer.Get();

        var confirm = new ContentDialog
        {
            Title = loc.GetLocalizedString("Settings_ClearLocalCertConfirm_Title"),
            Content = loc.GetLocalizedString("Settings_ClearLocalCertConfirm_Content"),
            PrimaryButtonText = loc.GetLocalizedString("Settings_ClearLocalCertConfirm_Primary"),
            CloseButtonText = loc.GetLocalizedString("Settings_ClearLocalCertConfirm_Secondary"),
            XamlRoot = this.Content.XamlRoot
        };

        var result = await confirm.ShowAsync();
        if (result != ContentDialogResult.Primary)
            return;

        try
        {
            var coreHost = App.GetService<ICoreHostService>();
            if (coreHost.State != CoreState.Ready)
            {
                var err = new ContentDialog
                {
                    Title = "错误",
                    Content = "核心未就绪，无法清除本地证书",
                    PrimaryButtonText = "OK",
                    XamlRoot = this.Content.XamlRoot
                };
                await err.ShowAsync();
                return;
            }

            // 调用清除本地证书（FFI 在 Core Bridge 内部线程池执行，UI 只 await）
            await coreHost.ClearLocalCertAsync();

            var done = new ContentDialog
            {
                Title = loc.GetLocalizedString("Settings_ClearLocalCertDone"),
                Content = loc.GetLocalizedString("Settings_ClearLocalCertDone_Content"),
                PrimaryButtonText = "OK",
                XamlRoot = this.Content.XamlRoot
            };
            await done.ShowAsync();
        }
        catch (Exception ex)
        {
            var err = new ContentDialog
            {
                Title = loc.GetLocalizedString("Settings_ClearLocalCertFailed"),
                Content = ex.Message,
                PrimaryButtonText = "OK",
                XamlRoot = this.Content.XamlRoot
            };
            await err.ShowAsync();
        }
    }

    private void RecentItemsCountBox_KeyDown(object sender, Microsoft.UI.Xaml.Input.KeyRoutedEventArgs e)
    {
        if (e.Key == Windows.System.VirtualKey.Enter)
        {
            // 回车时，让 NumberBox 失去焦点，触发 LostFocus 事件
            (sender as NumberBox)?.Focus(Microsoft.UI.Xaml.FocusState.Programmatic);
        }
    }

    private void RecentItemsCountBox_LostFocus(object sender, RoutedEventArgs e)
    {
        // 失去焦点时，值已经通过绑定更新到 ViewModel
        // 这里可以触发 MainViewModel 重新加载 RecentItems（如果需要）
        // 由于 MainViewModel 已经监听了设置变化，会自动重新加载
    }

    // 选择背景图片
    private async void SelectBackgroundImage_Click(object sender, RoutedEventArgs e)
    {
        try
        {
            var loc = Localizer.Get();

            // 创建文件选择器
            var picker = new FileOpenPicker();
            var windowHandle = WinRT.Interop.WindowNative.GetWindowHandle(App.MainWindow);
            WinRT.Interop.InitializeWithWindow.Initialize(picker, windowHandle);

            picker.ViewMode = PickerViewMode.Thumbnail;
            picker.SuggestedStartLocation = PickerLocationId.PicturesLibrary;
            picker.FileTypeFilter.Add(".jpg");
            picker.FileTypeFilter.Add(".jpeg");
            picker.FileTypeFilter.Add(".png");
            picker.FileTypeFilter.Add(".bmp");

            var file = await picker.PickSingleFileAsync();
            if (file == null)
                return;

            // 验证图片尺寸（最小 1920x600，推荐 2560x800 或更高）
            var minWidth = 1920;
            var minHeight = 600;
            var recommendedWidth = 2560;
            var recommendedHeight = 800;

            int width, height;
            using (var stream = await file.OpenAsync(FileAccessMode.Read))
            {
                var decoder = await BitmapDecoder.CreateAsync(stream);
                width = (int)decoder.PixelWidth;
                height = (int)decoder.PixelHeight;

                if (width < minWidth || height < minHeight)
                {
                    var error = new ContentDialog
                    {
                        Title = loc.GetLocalizedString("Settings_BackgroundImage_InvalidSize_Title"),
                        Content = string.Format(loc.GetLocalizedString("Settings_BackgroundImage_InvalidSize_Content"),
                            width, height, minWidth, minHeight, recommendedWidth, recommendedHeight),
                        PrimaryButtonText = "OK",
                        XamlRoot = this.Content.XamlRoot
                    };
                    await error.ShowAsync();
                    return;
                }

                // 如果尺寸小于推荐尺寸，给出警告但允许继续
                if (width < recommendedWidth || height < recommendedHeight)
                {
                    var warning = new ContentDialog
                    {
                        Title = loc.GetLocalizedString("Settings_BackgroundImage_LowResolution_Title"),
                        Content = string.Format(loc.GetLocalizedString("Settings_BackgroundImage_LowResolution_Content"),
                            width, height, recommendedWidth, recommendedHeight),
                        PrimaryButtonText = loc.GetLocalizedString("Settings_BackgroundImage_Continue"),
                        CloseButtonText = loc.GetLocalizedString("Settings_BackgroundImage_Cancel"),
                        XamlRoot = this.Content.XamlRoot
                    };
                    var result = await warning.ShowAsync();
                    if (result != ContentDialogResult.Primary)
                        return;
                }
            }

            // 复制文件到本地存储
            StorageFolder imagesFolder;
            if (ClipBridgeShell_CS.Helpers.RuntimeHelper.IsMSIX)
            {
                var localFolder = ApplicationData.Current.LocalFolder;
                imagesFolder = await localFolder.CreateFolderAsync("BackgroundImages", CreationCollisionOption.OpenIfExists);
            }
            else
            {
                // 背景图也跟随数据根目录，避免便携版把用户数据留在 LocalAppData。
                // 数据根解析含便携探测 + 目录创建（同步 IO），不能放在 UI 线程上。
                imagesFolder = await Task.Run(async () =>
                {
                    var localFolderPath = CoreConfigBuilder.ResolveDataRoot("ClipBridge");
                    var imagesFolderPath = Path.Combine(localFolderPath, "BackgroundImages");
                    if (!Directory.Exists(imagesFolderPath)) Directory.CreateDirectory(imagesFolderPath);
                    return await StorageFolder.GetFolderFromPathAsync(imagesFolderPath);
                });
            }

            // 删除旧的背景图片（如果存在）
            if (!string.IsNullOrEmpty(ViewModel.BackgroundImagePath))
            {
                try
                {
                    var oldFile = await StorageFile.GetFileFromPathAsync(ViewModel.BackgroundImagePath);
                    if (oldFile != null && oldFile.Path.StartsWith(imagesFolder.Path))
                    {
                        await oldFile.DeleteAsync();
                    }
                }
                catch
                {
                    // 忽略删除失败
                }
            }

            // 复制新文件
            var newFile = await file.CopyAsync(imagesFolder, $"background_{DateTime.Now.Ticks}.{file.FileType.TrimStart('.')}", NameCollisionOption.ReplaceExisting);

            // 保存路径到设置
            ViewModel.BackgroundImagePath = newFile.Path;

            var success = new ContentDialog
            {
                Title = loc.GetLocalizedString("Settings_BackgroundImage_Success_Title"),
                Content = string.Format(loc.GetLocalizedString("Settings_BackgroundImage_Success_Content"), width, height),
                PrimaryButtonText = "OK",
                XamlRoot = this.Content.XamlRoot
            };
            await success.ShowAsync();
        }
        catch (Exception ex)
        {
            var loc = Localizer.Get();
            var error = new ContentDialog
            {
                Title = loc.GetLocalizedString("Settings_BackgroundImage_Error_Title"),
                Content = $"{loc.GetLocalizedString("Settings_BackgroundImage_Error_Content")}: {ex.Message}",
                PrimaryButtonText = "OK",
                XamlRoot = this.Content.XamlRoot
            };
            await error.ShowAsync();
        }
    }

    // 重置背景图片为默认
    private async void ResetBackgroundImage_Click(object sender, RoutedEventArgs e)
    {
        var loc = Localizer.Get();

        var confirm = new ContentDialog
        {
            Title = loc.GetLocalizedString("Settings_BackgroundImage_ResetConfirm_Title"),
            Content = loc.GetLocalizedString("Settings_BackgroundImage_ResetConfirm_Content"),
            PrimaryButtonText = loc.GetLocalizedString("Settings_BackgroundImage_ResetConfirm_Primary"),
            CloseButtonText = loc.GetLocalizedString("Settings_BackgroundImage_ResetConfirm_Secondary"),
            XamlRoot = this.Content.XamlRoot
        };

        var result = await confirm.ShowAsync();
        if (result != ContentDialogResult.Primary)
            return;

        // 删除自定义背景图片文件（如果存在）
        if (!string.IsNullOrEmpty(ViewModel.BackgroundImagePath))
        {
            try
            {
                var file = await StorageFile.GetFileFromPathAsync(ViewModel.BackgroundImagePath);
                if (file != null)
                {
                    await file.DeleteAsync();
                }
            }
            catch
            {
                // 忽略删除失败
            }
        }

        // 清除设置
        ViewModel.BackgroundImagePath = null;

        var done = new ContentDialog
        {
            Title = loc.GetLocalizedString("Settings_BackgroundImage_ResetDone"),
            PrimaryButtonText = "OK",
            XamlRoot = this.Content.XamlRoot
        };
        await done.ShowAsync();
    }

    private async void LicenseLink_Click(object sender, RoutedEventArgs e)
    {
        var uri = new Uri("https://github.com/RyanZhou416/ClipBridge/blob/main/LICENSE");
        await Launcher.LaunchUriAsync(uri);
    }

    private async void GitHubLink_Click(object sender, RoutedEventArgs e)
    {
        var uri = new Uri("https://github.com/RyanZhou416/ClipBridge");
        await Launcher.LaunchUriAsync(uri);
    }
}
