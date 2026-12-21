using MonitorBridge.Core.Protocol;

namespace MonitorBridge.Core.Uac;

// Also compiled into the net48 UAC helper: no records, Span or init.
public enum UacOp : byte { Move = 1, Button = 2, Wheel = 3, Key = 4, ReleaseAll = 5 }

/// <summary>One input command from Monitor Bridge to the UAC helper: [op][flag1][flag2][0][x int32 LE][y int32 LE].</summary>
public struct UacCommand
{
    public const int Size = 12;
    public UacOp Op;
    public bool Flag1, Flag2;
    public int X, Y;

    public static UacCommand Move(int x, int y) => new UacCommand { Op = UacOp.Move, X = x, Y = y };
    public static UacCommand Button(MouseButtonKind b, bool down) => new UacCommand { Op = UacOp.Button, X = (int)b, Flag1 = down };
    public static UacCommand Wheel(bool horizontal, int delta) => new UacCommand { Op = UacOp.Wheel, Flag1 = horizontal, X = delta };
    public static UacCommand Key(ushort scan, bool extended, bool down, ushort vk) =>
        new UacCommand { Op = UacOp.Key, X = scan, Y = vk, Flag1 = extended, Flag2 = down };
    public static UacCommand ReleaseAll() => new UacCommand { Op = UacOp.ReleaseAll };

    public byte[] ToBytes()
    {
        var b = new byte[Size];
        b[0] = (byte)Op; b[1] = Flag1 ? (byte)1 : (byte)0; b[2] = Flag2 ? (byte)1 : (byte)0;
        WriteInt(b, 4, X); WriteInt(b, 8, Y);
        return b;
    }

    public static bool TryRead(byte[] frame, out UacCommand c)
    {
        c = default;
        if (frame == null || frame.Length != Size || frame[3] != 0 || frame[1] > 1 || frame[2] > 1) return false;
        var op = (UacOp)frame[0];
        int x = ReadInt(frame, 4), y = ReadInt(frame, 8);
        switch (op)
        {
            case UacOp.Move: case UacOp.Wheel: case UacOp.ReleaseAll: break;
            case UacOp.Button: if (x < 0 || x > (int)MouseButtonKind.X2) return false; break;
            case UacOp.Key: if (x < 0 || x > ushort.MaxValue || y < 0 || y > ushort.MaxValue) return false; break;
            default: return false;
        }
        c = new UacCommand { Op = op, Flag1 = frame[1] == 1, Flag2 = frame[2] == 1, X = x, Y = y };
        return true;
    }

    static void WriteInt(byte[] b, int at, int v) { b[at] = (byte)v; b[at + 1] = (byte)(v >> 8); b[at + 2] = (byte)(v >> 16); b[at + 3] = (byte)(v >> 24); }
    static int ReadInt(byte[] b, int at) => b[at] | b[at + 1] << 8 | b[at + 2] << 16 | b[at + 3] << 24;
}
