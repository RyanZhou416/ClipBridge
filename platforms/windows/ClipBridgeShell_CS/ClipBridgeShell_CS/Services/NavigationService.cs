using Microsoft.UI.Xaml.Controls;

namespace ClipBridgeShell_CS.Services;

/// <summary>
/// Thin wrapper around the shell's <see cref="Frame"/>. Page construction stays
/// with the WinUI frame; pages resolve their ViewModel from the app container.
/// </summary>
public sealed class NavigationService
{
    private readonly PageService _pageService;

    public NavigationService(PageService pageService)
    {
        _pageService = pageService;
    }

    public Frame? Frame
    {
        get; set;
    }

    public bool CanGoBack => Frame?.CanGoBack == true;

    public void NavigateTo(string pageKey, object? parameter = null)
    {
        var pageType = _pageService.GetPageType(pageKey);
        _ = Frame?.Navigate(pageType, parameter);
    }

    public void GoBack()
    {
        if (Frame?.CanGoBack == true)
        {
            Frame.GoBack();
        }
    }
}
