using System;
using Microsoft.UI.Xaml.Data;
using Microsoft.UI.Xaml.Media;
using Windows.UI;

namespace ClipBridgeShell_CS.Helpers;

/// <summary>日志级别画笔按页面主题更新，同一页复用画笔，避免逐行分配。</summary>
public sealed class LogLevelToColorConverter : IValueConverter
{
    private readonly SolidColorBrush[] _brushes = new SolidColorBrush[6];

    public LogLevelToColorConverter()
    {
        for (var i = 0; i < _brushes.Length; i++) _brushes[i] = new SolidColorBrush();
        SetDarkTheme(false);
    }

    public void SetDarkTheme(bool isDark)
    {
        for (var i = 0; i < _brushes.Length; i++) _brushes[i].Color = GetLevelColor(i, isDark);
    }

    internal static Color GetLevelColor(int level, bool isDark)
    {
        // 两套调色板分别针对浅色背景与深色背景。不能把浅色主题的深红/深蓝
        // 原样放在深色行上；更新共享画笔后，已实现的单元格也会立即变色。
        return (isDark, level) switch
        {
            (true, 1) => Color.FromArgb(255, 104, 215, 233),
            (true, 2) => Color.FromArgb(255, 122, 185, 255),
            (true, 3) => Color.FromArgb(255, 255, 209, 102),
            (true, 4) => Color.FromArgb(255, 255, 143, 143),
            (true, 5) => Color.FromArgb(255, 255, 180, 171),
            (true, _) => Color.FromArgb(255, 181, 181, 181),
            (false, 1) => Color.FromArgb(255, 0, 107, 124),
            (false, 2) => Color.FromArgb(255, 33, 111, 195),
            (false, 3) => Color.FromArgb(255, 138, 75, 0),
            (false, 4) => Color.FromArgb(255, 180, 35, 43),
            (false, 5) => Color.FromArgb(255, 147, 15, 32),
            _ => Color.FromArgb(255, 102, 102, 102)
        };
    }

    public object Convert(object value, Type targetType, object parameter, string language)
        => value is int level && level >= 0 && level < _brushes.Length ? _brushes[level] : _brushes[0];

    public object ConvertBack(object value, Type targetType, object parameter, string language)
        => throw new NotSupportedException();
}
