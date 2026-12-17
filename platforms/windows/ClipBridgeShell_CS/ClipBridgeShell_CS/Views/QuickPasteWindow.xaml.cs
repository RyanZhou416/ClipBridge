using ClipBridgeShell_CS.Services;
using ClipBridgeShell_CS.ViewModels;

using Microsoft.UI.Input;
using Microsoft.UI.Windowing;
using Microsoft.UI.Xaml;
using Microsoft.UI.Xaml.Controls;
using Microsoft.UI.Xaml.Input;

using Windows.System;
using Windows.UI.Core;

using NativeCore = global::ClipBridge.Native.Core;

namespace ClipBridgeShell_CS.Views;

// Pre-created hidden QuickPaste popup. Keyboard-first: ↑/↓ select, Enter paste,
// Shift+Enter copy only, Ctrl+F search, Esc hide. Deactivation hides the popup.
public sealed partial class QuickPasteWindow : Window
{
    private bool _watchDeactivation;

    public QuickPasteWindow(QuickPasteViewModel viewModel)
    {
        ViewModel = viewModel;
        InitializeComponent();
        ConfigureWindow();
        Root.PreviewKeyDown += OnPreviewKeyDown;
        Activated += OnActivated;
    }

    public QuickPasteViewModel ViewModel
    {
        get;
    }

    /// <summary>Raised for Esc, focus loss or any other hide request.</summary>
    public event Action? DismissRequested;

    /// <summary>Raised for Enter (auto-paste) and Shift+Enter (copy only).</summary>
    public event Action<NativeCore.HistoryItem, bool>? PasteRequested;

    public void PrepareForShow()
    {
        _watchDeactivation = true;
        SearchBox.Text = string.Empty;
        SearchBox.Focus(FocusState.Programmatic);
        if (ViewModel.SelectedItem is { } selected) HistoryList.ScrollIntoView(selected);
    }

    private void ConfigureWindow()
    {
        if (AppWindow.Presenter is OverlappedPresenter presenter)
        {
            presenter.SetBorderAndTitleBar(true, false);
            presenter.IsResizable = false;
            presenter.IsMaximizable = false;
            presenter.IsMinimizable = false;
        }

        var hwnd = WinRT.Interop.WindowNative.GetWindowHandle(this);
        Win32QuickPasteInterop.ApplyToolWindow(hwnd);
    }

    private void OnActivated(object sender, Microsoft.UI.Xaml.WindowActivatedEventArgs args)
    {
        if (_watchDeactivation && args.WindowActivationState == WindowActivationState.Deactivated)
        {
            DismissRequested?.Invoke();
        }
    }

    private void OnSearchTextChanged(object sender, TextChangedEventArgs args) =>
        _ = ViewModel.SetQueryAsync(SearchBox.Text);

    private void OnPreviewKeyDown(object sender, KeyRoutedEventArgs args)
    {
        var control = IsKeyDown(VirtualKey.Control);
        switch (args.Key)
        {
            case VirtualKey.Escape:
                args.Handled = true;
                DismissRequested?.Invoke();
                break;
            case VirtualKey.F when control:
                args.Handled = true;
                SearchBox.Focus(FocusState.Programmatic);
                break;
            case VirtualKey.Up:
                args.Handled = true;
                MoveSelection(-1);
                break;
            case VirtualKey.Down:
                args.Handled = true;
                MoveSelection(1);
                break;
            case VirtualKey.Enter:
                args.Handled = true;
                if (ViewModel.SelectedItem is { } selected)
                {
                    PasteRequested?.Invoke(selected.Item, IsKeyDown(VirtualKey.Shift));
                }

                break;
        }
    }

    private void MoveSelection(int delta)
    {
        ViewModel.MoveSelection(delta);
        if (ViewModel.SelectedItem is { } selected) HistoryList.ScrollIntoView(selected);
    }

    private static bool IsKeyDown(VirtualKey key)
    {
        var state = InputKeyboardSource.GetKeyStateForCurrentThread(key);
        return (state & CoreVirtualKeyStates.Down) == CoreVirtualKeyStates.Down;
    }
}
