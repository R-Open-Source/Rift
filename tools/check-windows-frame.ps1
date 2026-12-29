# Exercise the actual GPUI Win32 window only on the disposable build runner.
param([Parameter(Mandatory=$true)][string]$Executable)
$ErrorActionPreference = 'Stop'
if ($env:GITHUB_ACTIONS -ne "true" -or $env:RUNNER_ENVIRONMENT -ne "github-hosted") {
    throw 'Requires an isolated GitHub Windows runner'
}

Add-Type -TypeDefinition @'
using System;
using System.Runtime.InteropServices;
public static class RiftWindow {
    [StructLayout(LayoutKind.Sequential)] public struct RECT { public int left,top,right,bottom; }
    [StructLayout(LayoutKind.Sequential)] public struct POINT { public int x,y; }
    [DllImport("user32.dll")] public static extern bool GetWindowRect(IntPtr h, out RECT r);
    [DllImport("user32.dll")] public static extern bool GetClientRect(IntPtr h, out RECT r);
    [DllImport("user32.dll")] public static extern bool ClientToScreen(IntPtr h, ref POINT p);
    [DllImport("user32.dll")] public static extern uint GetDpiForWindow(IntPtr h);
    [DllImport("user32.dll")] public static extern IntPtr SetThreadDpiAwarenessContext(IntPtr context);
    [DllImport("user32.dll")] private static extern IntPtr SendMessageTimeoutW(
        IntPtr h, uint msg, IntPtr w, IntPtr l, uint flags, uint ms, out IntPtr answer);
    public static int Send(IntPtr h, uint msg, int x, int y) {
        IntPtr answer;
        int coords = (x & 65535) | (y << 16);
        var ok = SendMessageTimeoutW(h, msg, IntPtr.Zero, (IntPtr)coords, 2, 3000, out answer);
        if (ok == IntPtr.Zero) throw new Exception("Unresponsive Win32 window");
        return answer.ToInt32();
    }
}
'@

$previous = [RiftWindow]::SetThreadDpiAwarenessContext([IntPtr]::new(-4))
$app = Start-Process -FilePath (Resolve-Path $Executable).Path -PassThru
try {
    $until = [DateTime]::UtcNow.AddSeconds(30)
    do {
        Start-Sleep -Milliseconds 200
        $app.Refresh()
        if ($app.HasExited) { throw "Rift exited before opening its window ($($app.ExitCode))" }
        $hwnd = $app.MainWindowHandle
    } until ($hwnd -ne [IntPtr]::Zero -or [DateTime]::UtcNow -gt $until)
    if ($hwnd -eq [IntPtr]::Zero) { throw "Rift did not open a window" }
    $frame = New-Object RiftWindow+RECT
    $client = New-Object RiftWindow+RECT
    $origin = New-Object RiftWindow+POINT
    if (!([RiftWindow]::GetWindowRect($hwnd,[ref]$frame) -and
          [RiftWindow]::GetClientRect($hwnd,[ref]$client) -and
          [RiftWindow]::ClientToScreen($hwnd,[ref]$origin))) { throw "Missing window geometry" }
    $scale = [RiftWindow]::GetDpiForWindow($hwnd) / 96.0
    if ($scale -le 0 -or $client.right -lt 400 -or ($origin.y - $frame.top) -gt 12*$scale) {
        throw "A separate system caption still occupies the top of the Rift window"
    }
    # Send WM_MOUSEMOVE and WM_NCHITTEST just to this child. Never move the system cursor.
    $y = [int](23*$scale)
    foreach ($probe in @(@(32,1,"tab"), @(-178,2,"drag"), @(-115,8,"minimize"),
                         @(-69,9,"maximize"), @(-23,20,"close"))) {
        $x = [int]($probe[0]*$scale)
        if ($x -lt 0) { $x += $client.right }
        for ($pass = 0; $pass -lt 40; $pass++) {
            [void][RiftWindow]::Send($hwnd,0x0200,$x,$y)
            Start-Sleep -Milliseconds 100
            $result = [RiftWindow]::Send($hwnd,0x0084,($origin.x+$x),($origin.y+$y))
            if ($result -eq $probe[1]) { break }
        }
        if ($result -ne $probe[1]) { throw "Unexpected Win32 region $result at $($probe[2])" }
        Write-Output "Verified $($probe[2]) at native scale $scale"
    }
} finally {
    [void][RiftWindow]::SetThreadDpiAwarenessContext($previous)
    if (!$app.HasExited) {
        [void]$app.CloseMainWindow()
        if (!$app.WaitForExit(9000)) { $app.Kill() }
    }
    $app.Dispose()
}
