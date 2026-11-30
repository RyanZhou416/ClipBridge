namespace ClipBridgeShell_CS.Helpers;

/// <summary>Win32 uses the same modal loop for moving and sizing. Only a confirmed move may freeze the view.</summary>
internal struct WindowMoveGesture
{
    private State _state;

    private enum State
    {
        Idle,
        Pending,
        Moving,
        Sizing
    }

    internal bool Enter()
    {
        if (_state != State.Idle)
        {
            return false;
        }

        _state = State.Pending;
        return true;
    }

    internal bool TryStartMoving()
    {
        if (_state != State.Pending)
        {
            return false;
        }

        _state = State.Moving;
        return true;
    }

    internal void OnSizing()
    {
        if (_state != State.Idle)
        {
            _state = State.Sizing;
        }
    }

    internal void Exit() => _state = State.Idle;
}
