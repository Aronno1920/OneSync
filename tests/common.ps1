# Shared by the test scripts. Everything happens in target\tests.
$root = Split-Path $PSScriptRoot -Parent
$work = "$root\target\tests"
$bin = "$work\bin"
$window = "$work\window"     # folders of the window tests: data, A, B, C, shots
$title = 'OneSync automated test'
$testId = 'app.onesync.test'
# Where the test copy keeps the beginning of the free edition. Every test script begins with all days.
$days = 'HKCU:\Software\bdSpark\OneSync test copy'
function Reset-Days { Remove-Item $days -Recurse -Force -ErrorAction SilentlyContinue }
Reset-Days
$activation = ''             # a key for the profiles that are saved, if the program should be activated
$noScreen = 'there is no screen, because Remote Desktop is disconnected or minimized, or the computer is locked'

function Write-Check([string]$Name, [bool]$Passed, $Detail = '') {
    if ($Passed) { "ok   $Name" } else { "FAIL $Name   <<$Detail>>" }
}

function Save-Text([string]$Path, [string]$Text) {
    [IO.File]::WriteAllText($Path, $Text, (New-Object Text.UTF8Encoding $false))
}

function New-EmptyFolder([string[]]$Path) {
    foreach ($p in $Path) {
        if (-not $p.StartsWith("$work\")) { throw "Not a test folder: $p" }
        # Unlike Remove-Item, rd never follows links.
        if (Test-Path $p) { cmd /c "rd /s /q `"$p`"" }
        New-Item -ItemType Directory -Force $p | Out-Null
    }
}

function Get-Root([string]$Id, [string]$Path) { @{ id = $Id; location = @{ type = 'folder'; path = $Path } } }

# The tests look for English texts, whatever the language of Windows is.
function Save-Profile([string]$DataDir, $Jobs, $Groups = @(), $Settings = @{}) {
    if (-not $Settings.ContainsKey('language')) { $Settings = $Settings + @{ language = 'en' } }
    $content = @{ name = 'Test'; settings = $Settings; jobs = @($Jobs); groups = @($Groups) }
    Save-Text "$DataDir\settings.json" ($content | ConvertTo-Json -Depth 9)
    if ($activation) { Save-Text "$DataDir\activation.txt" $activation }
}

# Small folders to start with: A has more than B, C is empty.
function Reset-WindowFolders {
    Reset-Days
    New-EmptyFolder "$window\data", "$window\A", "$window\B", "$window\C"
    Save-Profile "$window\data" @()
    New-Item -ItemType Directory -Force "$window\shots", "$window\A\Projects", "$window\A\Docs", "$window\B\Docs" | Out-Null
    Save-Text "$window\A\Docs\readme.txt" "one`r`n"
    Save-Text "$window\A\Projects\plan.txt" "plan`r`n"
    [IO.File]::WriteAllBytes("$window\A\Projects\photo.jpg", (New-Object byte[] 3500000))
    Save-Text "$window\B\Docs\only-b.txt" "old`r`n"
}

function Start-TestApp([string[]]$Options) {
    $p = Start-Process "$bin\OneSync.exe" -ArgumentList (@('--data-dir', "`"$window\data`"") + $Options) -PassThru
    $null = $p.Handle   # keeps the exit code available
    $p
}

function Stop-TestApp($Process) {
    if ($Process -and -not $Process.HasExited) { Stop-Process -Id $Process.Id -Force; [void]$Process.WaitForExit(5000) }
}

# The notifications of a program that Windows keeps in its list, also without a screen.
$notifications = [Windows.UI.Notifications.ToastNotificationManager, Windows.UI.Notifications, ContentType = WindowsRuntime]
function Get-Notifications([string]$Sender) {
    try { $notifications::History.GetHistory($Sender) | ForEach-Object { $_.Content.InnerText } } catch { <# no such sender #> }
}
function Clear-Notifications([string]$Sender) {
    try { $notifications::History.Clear($Sender) } catch { <# as above #> }
    Remove-Item "HKCU:\Software\Microsoft\Windows\CurrentVersion\Notifications\Settings\$Sender" -Recurse -Force -ErrorAction SilentlyContinue
}

# Removes what Windows and WebView2 keep for a copy. Its browser processes need a moment to end.
function Remove-Traces([string]$Sender) {
    Clear-Notifications $Sender
    Reset-Days
    Remove-Item "HKCU:\Software\Classes\AppUserModelId\$Sender" -Recurse -Force -ErrorAction SilentlyContinue
    foreach ($d in "$env:LOCALAPPDATA\$Sender", "$env:APPDATA\$Sender") {
        for ($i = 0; $i -lt 20 -and (Test-Path $d); $i++) {
            cmd /c "rd /s /q `"$d`" 2>nul"
            if (Test-Path $d) { Start-Sleep -Milliseconds 500 }
        }
    }
}

# Runs a console program and reports its time and highest memory use.
function Measure-Run([string]$Title, [string]$Program, [string]$Arguments, [int]$Good) {
    $p = New-Object Diagnostics.Process
    $p.StartInfo.FileName = $Program; $p.StartInfo.Arguments = $Arguments
    $p.StartInfo.UseShellExecute = $false; $p.StartInfo.RedirectStandardOutput = $true; $p.StartInfo.CreateNoWindow = $true
    $watch = [Diagnostics.Stopwatch]::StartNew()
    [void]$p.Start()
    $null = $p.StandardOutput.ReadToEndAsync()
    $peak = 0
    while (-not $p.HasExited) { try { $p.Refresh(); $peak = [Math]::Max($peak, $p.PeakWorkingSet64) } catch { }; Start-Sleep -Milliseconds 20 }
    Write-Check ('{0}: {1:N1} s, {2:N0} MB memory' -f $Title, $watch.Elapsed.TotalSeconds, ($peak / 1MB)) ($p.ExitCode -eq $Good) "code $($p.ExitCode)"
}

# Runs one script against the window of a program that has been started already.
function Invoke-WindowScript([string]$Name) {
    $env:ONESYNC_TEST = $window
    $env:ONESYNC_BIN = $bin
    node "$PSScriptRoot\window\driver.mjs" "$PSScriptRoot\window\$Name.mjs"
}

if (-not ('OneSyncTest.Native' -as [type])) {
    Add-Type @"
using System; using System.Runtime.InteropServices; using System.Text; using System.Threading;
namespace OneSyncTest {
  public static class Native {
    delegate bool Each(IntPtr h, IntPtr l);
    [DllImport("user32.dll")] static extern bool EnumWindows(Each p, IntPtr l);
    [DllImport("user32.dll")] static extern bool EnumChildWindows(IntPtr h, Each p, IntPtr l);
    [DllImport("user32.dll")] static extern uint GetWindowThreadProcessId(IntPtr h, out uint pid);
    [DllImport("user32.dll", CharSet=CharSet.Unicode)] static extern int GetWindowText(IntPtr h, StringBuilder s, int n);
    [DllImport("user32.dll", CharSet=CharSet.Unicode)] static extern int GetClassName(IntPtr h, StringBuilder s, int n);
    [DllImport("user32.dll")] static extern int GetDlgCtrlID(IntPtr h);
    [DllImport("user32.dll")] static extern bool IsWindowVisible(IntPtr h);
    [DllImport("user32.dll")] static extern bool PostMessage(IntPtr h, uint m, IntPtr w, IntPtr l);
    [DllImport("user32.dll", CharSet=CharSet.Unicode)] static extern IntPtr SendMessageTimeout(IntPtr h, uint m, IntPtr w, string l, uint f, uint t, out IntPtr r);
    [DllImport("user32.dll")] static extern bool IsZoomed(IntPtr h);
    [DllImport("user32.dll")] static extern bool IsIconic(IntPtr h);
    [DllImport("user32.dll")] static extern bool GetWindowRect(IntPtr h, out Box r);
    [DllImport("user32.dll")] static extern bool GetClientRect(IntPtr h, out Box r);
    [DllImport("dwmapi.dll")] static extern int DwmGetWindowAttribute(IntPtr h, int a, out int value, int size);
    [DllImport("user32.dll")] static extern bool SystemParametersInfo(uint a, uint n, ref Box b, uint f);
    [DllImport("user32.dll")] static extern IntPtr MonitorFromWindow(IntPtr h, uint f);
    [DllImport("user32.dll")] static extern bool GetMonitorInfo(IntPtr m, ref Screen s);
    [DllImport("user32.dll")] static extern int GetWindowLong(IntPtr h, int n);
    [DllImport("user32.dll")] static extern bool MoveWindow(IntPtr h, int x, int y, int width, int height, bool draw);
    [DllImport("user32.dll")] static extern IntPtr GetForegroundWindow();
    [DllImport("user32.dll")] static extern IntPtr OpenInputDesktop(uint f, bool inherit, uint access);
    [DllImport("user32.dll")] static extern bool CloseDesktop(IntPtr d);
    [StructLayout(LayoutKind.Sequential)] struct Box { public int Left, Top, Right, Bottom; }
    [StructLayout(LayoutKind.Sequential)] struct Screen { public int Size; public Box All, Free; public uint Flags; }
    static string Class(IntPtr h) { var b = new StringBuilder(200); GetClassName(h, b, 200); return b.ToString(); }
    static string Text(IntPtr h) { var b = new StringBuilder(200); GetWindowText(h, b, 200); return b.ToString(); }
    static IntPtr Find(uint pid, Func<IntPtr, bool> wanted) {
      IntPtr found = IntPtr.Zero;
      EnumWindows((h, l) => { uint p; GetWindowThreadProcessId(h, out p); if (p != pid || !wanted(h)) return true; found = h; return false; }, IntPtr.Zero);
      return found;
    }
    public static IntPtr WindowOf(uint pid, string title) { return Find(pid, h => Text(h) == title); }
    public static IntPtr DialogOf(uint pid) { return Find(pid, h => Class(h) == "#32770" && IsWindowVisible(h)); }
    /// The splash screen, as long as it can be seen.
    public static IntPtr SplashOf(uint pid) { return Find(pid, h => Class(h) == "OneSyncSplash" && IsWindowVisible(h)); }
    /// Without a screen, windows cannot come to the front or be photographed.
    public static bool HasScreen() { IntPtr d = OpenInputDesktop(0, false, 1); return d != IntPtr.Zero && CloseDesktop(d); }
    public static bool InFront(IntPtr h) { return GetForegroundWindow() == h; }
    /// Windows can hold a window back that it calls visible. Then nobody can see it.
    public static bool Visible(IntPtr h) { int held; return IsWindowVisible(h) && (DwmGetWindowAttribute(h, 14, out held, 4) != 0 || held == 0); }
    public static void Close(IntPtr h) { PostMessage(h, 0x10, IntPtr.Zero, IntPtr.Zero); }
    /// What the buttons in the title bar send.
    public static void Restore(IntPtr h) { PostMessage(h, 0x112, (IntPtr)0xF120, IntPtr.Zero); }
    public static void Maximize(IntPtr h) { PostMessage(h, 0x112, (IntPtr)0xF030, IntPtr.Zero); }
    public static void Minimize(IntPtr h) { PostMessage(h, 0x112, (IntPtr)0xF020, IntPtr.Zero); }
    public static bool Minimized(IntPtr h) { return IsIconic(h); }
    /// Whether the title bar has buttons for minimizing, maximizing and closing.
    public static bool HasButtons(IntPtr h) { return (GetWindowLong(h, -16) & 0xB0000) == 0xB0000; }
    /// How far a window reaches beyond its screen without the taskbar: left, top, right and bottom.
    static int[] Over(IntPtr h, out Box w, out Box free) {
      GetWindowRect(h, out w);
      var s = new Screen(); s.Size = Marshal.SizeOf(s); GetMonitorInfo(MonitorFromWindow(h, 2), ref s); free = s.Free;
      return new[] { free.Left - w.Left, free.Top - w.Top, w.Right - free.Right, w.Bottom - free.Bottom };
    }
    /// Maximized, covering the whole screen except for the taskbar, and covered by its page.
    public static bool Fills(IntPtr h) {
      Box w, free, inside, page = new Box();
      foreach (int n in Over(h, out w, out free)) if (n < 0 || n > 20) return false;
      GetClientRect(h, out inside);
      EnumChildWindows(h, (c, l) => { GetWindowRect(c, out page); return false; }, IntPtr.Zero);
      return IsZoomed(h) && page.Right - page.Left == inside.Right && page.Bottom - page.Top == inside.Bottom;
    }
    /// Notes what the user gets to see of the window of a program, until "Watched" is called.
    static Thread eye; static volatile bool open; static int complete, other, gone;
    public static void Watch(uint pid) {
      complete = other = gone = 0; open = true;
      eye = new Thread(() => {
        IntPtr h = IntPtr.Zero;
        for (bool before = false; open; Thread.Sleep(1)) {
          if (h == IntPtr.Zero) h = WindowOf(pid, "OneSync");
          bool now = Visible(h) && !IsIconic(h);
          if (now) { if (Fills(h)) complete++; else other++; } else if (before) gone++;
          before = now;
        }
      });
      eye.IsBackground = true; eye.Start();
    }
    /// What was wrong, or nothing if it was complete at every moment since it appeared.
    public static string Watched() {
      open = false; eye.Join();
      return complete > 0 && other + gone == 0 ? "" : "complete " + complete + " times, incomplete " + other + " times, disappeared " + gone + " times";
    }
    /// What the taskbar leaves free of the main screen: left, top, right and bottom.
    public static int[] Free() { var b = new Box(); SystemParametersInfo(0x30, 0, ref b, 0); return new[] { b.Left, b.Top, b.Right, b.Bottom }; }
    /// Changed for a moment, it is like another screen. Other programs are not told.
    public static void SetFree(int left, int top, int right, int bottom) {
      var b = new Box(); b.Left = left; b.Top = top; b.Right = right; b.Bottom = bottom;
      SystemParametersInfo(0x2F, 0, ref b, 0);
    }
    /// Completely on the screen, except for the invisible borders for changing the size.
    public static bool OnScreen(IntPtr h) {
      Box w, free;
      foreach (int n in Over(h, out w, out free)) if (n > 20) return false;
      return true;
    }
    /// In the middle of the screen, and in both directions less than two thirds of it.
    public static bool SmallInMiddle(IntPtr h) {
      Box w, free; int[] over = Over(h, out w, out free);
      return Math.Abs(over[0] - over[2]) <= 1 && Math.Abs(over[1] - over[3]) <= 1
        && 3 * (w.Right - w.Left) < 2 * (free.Right - free.Left) && 3 * (w.Bottom - w.Top) < 2 * (free.Bottom - free.Top);
    }
    public static void Move(IntPtr h, int x, int y, int width, int height) { MoveWindow(h, x, y, width, height, true); }
    public static string Place(IntPtr h) { Box w; GetWindowRect(h, out w); return (IsZoomed(h) ? "maximized " : "") + w.Left + "," + w.Top + "," + (w.Right - w.Left) + "," + (w.Bottom - w.Top); }
    /// Type a path into the folder dialog of Windows and press "Select Folder".
    public static bool ChooseFolder(IntPtr dialog, string path) {
      IntPtr edit = IntPtr.Zero, button = IntPtr.Zero, r;
      EnumChildWindows(dialog, (h, l) => { if (Class(h) == "Edit" && GetDlgCtrlID(h) == 1152) edit = h; if (Class(h) == "Button" && GetDlgCtrlID(h) == 1) button = h; return true; }, IntPtr.Zero);
      if (edit == IntPtr.Zero || button == IntPtr.Zero) return false;
      SendMessageTimeout(edit, 0x0C, IntPtr.Zero, path, 2, 3000, out r);
      System.Threading.Thread.Sleep(300);
      PostMessage(button, 0xF5, IntPtr.Zero, IntPtr.Zero);
      return true;
    }
  }
}
"@
}
