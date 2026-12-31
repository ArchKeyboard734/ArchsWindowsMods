# Build AWM, and only when that worked swap it in for the one that is running.
#   .\relaunch.ps1               build, then swap
#   .\relaunch.ps1 -Exe <path>   swap in an exe that is already built
param([string]$Exe)
$ErrorActionPreference = 'Stop'
$live = Join-Path $PSScriptRoot 'target\x86_64-pc-windows-gnu\release\awm.exe'

if (-not $Exe) {
    # a target folder of its own: the running awm.exe is locked
    $next = Join-Path $PSScriptRoot 'target\next'
    $cargo = Get-Command cargo -ErrorAction SilentlyContinue
    $cargo = if ($cargo) { $cargo.Source } else { Join-Path $env:USERPROFILE '.cargo\bin\cargo.exe' }
    # the same compiler and flags as the releases (.github/workflows/release.yml), so what is seen
    # here is what everyone gets
    $want = [regex]::Match((Get-Content -Raw (Join-Path $PSScriptRoot '.github\workflows\release.yml')), 'RUST_VERSION: "([^"]+)"').Groups[1].Value
    $have = (& (Join-Path (Split-Path $cargo) 'rustc.exe') --version).Split(' ')[1]
    if ($have -ne $want) { throw "This PC has Rust $have, the releases are built with $want. Set RUST_VERSION in release.yml to $have (or install $want), then run this again." }
    & $cargo build --release --locked --manifest-path (Join-Path $PSScriptRoot 'Cargo.toml') --target-dir $next
    if ($LASTEXITCODE -ne 0) { throw 'The build failed; the running AWM was left alone.' }
    $Exe = Join-Path $next 'x86_64-pc-windows-gnu\release\awm.exe'
}
$Exe = (Resolve-Path $Exe).Path

Add-Type -Namespace AWM -Name Win -MemberDefinition @'
[DllImport("user32.dll")] public static extern bool PostThreadMessage(uint id, uint msg, IntPtr w, IntPtr l);
[DllImport("user32.dll")] public static extern bool PostMessage(IntPtr h, uint msg, IntPtr w, IntPtr l);
[DllImport("user32.dll", CharSet = CharSet.Unicode)] public static extern IntPtr FindWindowEx(IntPtr parent, IntPtr after, string cls, string title);
'@

# a running exe can't be overwritten, but it can be renamed: everything is ready before AWM goes
New-Item -ItemType Directory -Force (Split-Path $live) | Out-Null
$old = Join-Path (Split-Path $live) 'awm.old.exe'
$new = Join-Path (Split-Path $live) 'awm.new.exe'
Copy-Item $Exe $new -Force
# the backup is the version that is running now, wherever it runs from
$running = @(Get-Process awm, awm.old -ErrorAction SilentlyContinue)
# (Windows doesn't tell where an AWM that is running as administrator is: that is the usual place)
$good = if ($running -and $running[0].Path) { $running[0].Path } else { $live }
if ($good -ne $old -and (Test-Path $good)) {
    if (Test-Path $old) { Remove-Item $old -Force }
    Move-Item $good $old
}
if (Test-Path $live) { Remove-Item $live -Force }
Move-Item $new $live

# WM_QUIT lets it save an image that is being edited and put everything back (hidden windows, the
# Windows taskbar) before it ends
$t = [Diagnostics.Stopwatch]::StartNew()
# one that is running as administrator only listens to this (WM_QUIT_AWM in src/tray.rs)
$tray = [AWM.Win]::FindWindowEx([IntPtr]-3, [IntPtr]::Zero, 'AWMTray', 'AWM')
if ($tray -ne [IntPtr]::Zero) { [void][AWM.Win]::PostMessage($tray, 0x8003, [IntPtr]::Zero, [IntPtr]::Zero) }
foreach ($p in $running) {
    foreach ($th in $p.Threads) { [void][AWM.Win]::PostThreadMessage($th.Id, 0x12, [IntPtr]::Zero, [IntPtr]::Zero) }
}
foreach ($p in $running) {
    if (-not $p.WaitForExit(8000)) { Stop-Process -Id $p.Id -Force; [void]$p.WaitForExit(3000) }
}
# through Explorer, so it runs as if it was opened by hand, whatever ran this script
Start-Process explorer.exe -ArgumentList "`"$live`""
while (-not ($n = Get-Process awm -ErrorAction SilentlyContinue) -and $t.ElapsedMilliseconds -lt 10000) { Start-Sleep -Milliseconds 50 }
$ms = $t.ElapsedMilliseconds
# with "Run as administrator" on, it ends as soon as the user lets an elevated one take over
if (-not $n -or ($n.WaitForExit(4000) -and -not ($n = Get-Process awm -ErrorAction SilentlyContinue))) {
    # it didn't last: back to the version before, so there is a taskbar
    Move-Item $live $new
    Copy-Item $old $live
    Start-Process explorer.exe -ArgumentList "`"$live`""
    throw "The new AWM ended right after it started; the version before is running again. The new one is $new"
}
"AWM restarted in $ms ms (process $($n.Id))"
