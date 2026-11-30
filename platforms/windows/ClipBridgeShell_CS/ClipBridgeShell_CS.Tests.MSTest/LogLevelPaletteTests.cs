using ClipBridgeShell_CS.Helpers;
using Windows.UI;

namespace ClipBridgeShell_CS.Tests.MSTest;

[TestClass]
public class LogLevelPaletteTests
{
    [TestMethod]
    [DataRow(false)]
    [DataRow(true)]
    public void AllLevels_HaveReadableContrastAgainstNormalAndSelectedRows(bool isDark)
    {
        var backgrounds = isDark ? new byte[] { 32, 51 } : new byte[] { 255, 243 };
        for (var level = 0; level <= 5; level++)
        {
            var foreground = LogLevelToColorConverter.GetLevelColor(level, isDark);
            Assert.AreEqual((byte)255, foreground.A);
            foreach (var background in backgrounds)
            {
                var contrast = Contrast(foreground, Color.FromArgb(255, background, background, background));
                Assert.IsTrue(contrast >= 4.5, $"level={level}, dark={isDark}, background={background}, contrast={contrast:F2}");
            }
        }
    }

    private static double Contrast(Color foreground, Color background)
    {
        static double Linear(byte channel)
        {
            var value = channel / 255.0;
            return value <= 0.04045 ? value / 12.92 : Math.Pow((value + 0.055) / 1.055, 2.4);
        }
        static double Luminance(Color color) => 0.2126 * Linear(color.R) + 0.7152 * Linear(color.G) + 0.0722 * Linear(color.B);
        var a = Luminance(foreground);
        var b = Luminance(background);
        return (Math.Max(a, b) + 0.05) / (Math.Min(a, b) + 0.05);
    }
}
