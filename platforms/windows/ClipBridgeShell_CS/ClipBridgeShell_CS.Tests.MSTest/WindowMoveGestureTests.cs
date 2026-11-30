using ClipBridgeShell_CS.Helpers;

namespace ClipBridgeShell_CS.Tests.MSTest;

[TestClass]
public sealed class WindowMoveGestureTests
{
    [TestMethod]
    public void EdgeResizeDoesNotEnableMoveOptimization()
    {
        var gesture = new WindowMoveGesture();

        Assert.IsTrue(gesture.Enter());
        gesture.OnSizing();
        Assert.IsFalse(gesture.TryStartMoving());
        Assert.IsFalse(gesture.Enter());
        gesture.OnSizing();
        Assert.IsFalse(gesture.TryStartMoving());
    }

    [TestMethod]
    public void ConfirmedMoveStartsOncePerGesture()
    {
        var gesture = new WindowMoveGesture();

        Assert.IsFalse(gesture.TryStartMoving());
        Assert.IsTrue(gesture.Enter());
        Assert.IsTrue(gesture.TryStartMoving());
        Assert.IsFalse(gesture.Enter());
        Assert.IsFalse(gesture.TryStartMoving());

        gesture.Exit();
        Assert.IsTrue(gesture.Enter());
        Assert.IsTrue(gesture.TryStartMoving());
    }

    [TestMethod]
    public void ResizeOrCancellationDoesNotPreventTheNextTitleBarMove()
    {
        var gesture = new WindowMoveGesture();
        gesture.Enter();
        gesture.OnSizing();
        gesture.Exit();

        gesture.Enter();
        gesture.Exit();

        Assert.IsFalse(gesture.TryStartMoving());
        Assert.IsTrue(gesture.Enter());
        Assert.IsTrue(gesture.TryStartMoving());
    }
}
