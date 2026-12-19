using ClipBridgeShell_CS.Helpers;
using ClipBridgeShell_CS.Models;
using ClipBridgeShell_CS.Services;
using ClipBridgeShell_CS.ViewModels;

using Microsoft.UI.Xaml;
using Microsoft.UI.Xaml.Automation;
using Microsoft.UI.Xaml.Controls;
using Microsoft.UI.Xaml.Input;
using Microsoft.UI.Xaml.Navigation;

using Windows.System;

namespace ClipBridgeShell_CS.Views;

public sealed partial class ShellPage : Page
{
    private readonly LocalSettingsService _settings;
    private readonly NavigationService _navigation;
    private readonly PageService _pageService;
    private bool _syncingSelection;
    private bool _titleBarAttached;

    public ShellPage()
    {
        ViewModel = App.GetService<ShellViewModel>();
        InitializeComponent();

        _settings = App.GetService<LocalSettingsService>();
        _settings.Changed += OnSettingsChanged;
        _navigation = App.GetService<NavigationService>();
        _pageService = App.GetService<PageService>();
        _navigation.Frame = ContentFrame;

        App.AppTitlebar = AppTitleBarText;
        AppTitleBarText.Text = LocalizationService.GetString("AppDisplayName", "ClipBridge");
        ApplyLogsNavigationVisibility();

        ContentFrame.Navigated += OnContentFrameNavigated;
        KeyboardAccelerators.Add(BuildKeyboardAccelerator(VirtualKey.Left, VirtualKeyModifiers.Menu));
        KeyboardAccelerators.Add(BuildKeyboardAccelerator(VirtualKey.GoBack));
    }

    public ShellViewModel ViewModel
    {
        get;
    }

    /// <summary>
    /// Enables the custom title bar once the window that hosts this page exists.
    /// Called by <see cref="App"/> right after MainWindow is created, and again from
    /// Loaded as a fallback; it is idempotent.
    /// </summary>
    internal void AttachCustomTitleBar()
    {
        if (_titleBarAttached || App.MainWindow is not { } mainWindow)
        {
            return;
        }

        mainWindow.ExtendsContentIntoTitleBar = true;
        mainWindow.SetTitleBar(AppTitleBar);
        App.AppTitlebar = AppTitleBarText;
        TitleBarHelper.UpdateTitleBar(RequestedTheme);
        _titleBarAttached = true;
        UpdateTitleBarMargin();
    }

    private void OnLoaded(object sender, RoutedEventArgs e)
    {
        AttachCustomTitleBar();
        UpdateTitleBarMargin();

        if (ContentFrame.Content is null)
        {
            // The Frame.Navigated handler selects the matching navigation item.
            _navigation.NavigateTo(ShellPageKeys.Home);
        }
    }

    private void NavigationViewControl_Loaded(object sender, RoutedEventArgs e)
    {
        if (NavigationViewControl.SettingsItem is NavigationViewItem settings)
        {
            App.SettingsNavItem = settings;
            ApplySettingsItemText(settings);
        }
    }

    private void NavigationViewControl_DisplayModeChanged(
        NavigationView sender,
        NavigationViewDisplayModeChangedEventArgs args)
    {
        UpdateTitleBarMargin();
    }

    private void OnNavigationSelectionChanged(
        NavigationView sender,
        NavigationViewSelectionChangedEventArgs args)
    {
        if (_syncingSelection)
        {
            return;
        }

        var pageKey = args.IsSettingsSelected
            ? ShellPageKeys.Settings
            : (args.SelectedItem as NavigationViewItem)?.Tag as string;
        if (pageKey is not null)
        {
            _navigation.NavigateTo(pageKey);
        }
    }

    private void OnBackRequested(NavigationView sender, NavigationViewBackRequestedEventArgs args)
    {
        if (_navigation.CanGoBack)
        {
            _navigation.GoBack();
        }
    }

    private void OnContentFrameNavigated(object sender, NavigationEventArgs e)
    {
        ViewModel.IsBackEnabled = ContentFrame.CanGoBack;
        SyncNavigationSelection(e.SourcePageType);
    }

    private void OnSettingsChanged(object? sender, HostPreferences preferences)
    {
        if (DispatcherQueue.HasThreadAccess)
        {
            ApplyLogsNavigationVisibility();
        }
        else
        {
            _ = DispatcherQueue.TryEnqueue(ApplyLogsNavigationVisibility);
        }
    }

    private void ApplyLogsNavigationVisibility()
    {
        LogsNavigationItem.Visibility = _settings.Current.EnableLogsPage
            ? Visibility.Visible
            : Visibility.Collapsed;
    }

    private static void ApplySettingsItemText(NavigationViewItem settings)
    {
        var label = LocalizationService.GetString("Shell_Settings.Text", "Settings");
        settings.Content = label;
        AutomationProperties.SetName(settings, label);
    }

    private void SyncNavigationSelection(Type? sourcePageType)
    {
        if (sourcePageType is null)
        {
            return;
        }

        _syncingSelection = true;
        try
        {
            if (sourcePageType == typeof(SettingsPage))
            {
                if (NavigationViewControl.SettingsItem is { } settingsItem)
                {
                    NavigationViewControl.SelectedItem = settingsItem;
                }

                return;
            }

            foreach (var item in NavigationViewControl.MenuItems.OfType<NavigationViewItem>())
            {
                if (item.Tag is string key && _pageService.GetPageType(key) == sourcePageType)
                {
                    NavigationViewControl.SelectedItem = item;
                    return;
                }
            }
        }
        finally
        {
            _syncingSelection = false;
        }
    }

    private void UpdateTitleBarMargin()
    {
        AppTitleBar.Margin = new Thickness(
            NavigationViewControl.CompactPaneLength
                * (NavigationViewControl.DisplayMode == NavigationViewDisplayMode.Minimal ? 2 : 1),
            AppTitleBar.Margin.Top,
            AppTitleBar.Margin.Right,
            AppTitleBar.Margin.Bottom);
    }

    private static KeyboardAccelerator BuildKeyboardAccelerator(
        VirtualKey key,
        VirtualKeyModifiers? modifiers = null)
    {
        var keyboardAccelerator = new KeyboardAccelerator { Key = key };
        if (modifiers.HasValue)
        {
            keyboardAccelerator.Modifiers = modifiers.Value;
        }

        keyboardAccelerator.Invoked += OnKeyboardAcceleratorInvoked;
        return keyboardAccelerator;
    }

    private static void OnKeyboardAcceleratorInvoked(
        KeyboardAccelerator sender,
        KeyboardAcceleratorInvokedEventArgs args)
    {
        var navigation = App.GetService<NavigationService>();
        var canGoBack = navigation.CanGoBack;
        if (canGoBack)
        {
            navigation.GoBack();
        }

        args.Handled = canGoBack;
    }
}
