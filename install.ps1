# Installs machine-lock on Windows, or updates it: the same call does both.
#
#   powershell -c "irm https://github.com/mateusz28011/machine-lock/releases/latest/download/install.ps1 | iex"
#
# MACHINE_LOCK_BIN      the folder for the program; otherwise where it is already, or
#                       %LOCALAPPDATA%\Programs\machine-lock, which is then added to your Path
# MACHINE_LOCK_RELEASE  another place to take the packages from, an address or a folder
& {
    $ErrorActionPreference = 'Stop'
    $ProgressPreference = 'SilentlyContinue'   # the bar makes a download many times slower
    [Net.ServicePointManager]::SecurityProtocol = [Net.ServicePointManager]::SecurityProtocol -bor 3072   # TLS 1.2

    $hash = { [BitConverter]::ToString([Security.Cryptography.SHA256]::Create().ComputeHash([IO.File]::ReadAllBytes($args[0]))) -replace '-' }

    $from = $env:MACHINE_LOCK_RELEASE
    if (-not $from) { $from = 'https://github.com/mateusz28011/machine-lock/releases/latest/download' }
    $package = 'machine-lock-x86_64-pc-windows-msvc'
    $folder = $env:MACHINE_LOCK_BIN
    if (-not $folder) {
        $present = Get-Command machine-lock.exe -CommandType Application -ErrorAction SilentlyContinue | Select-Object -First 1
        if ($present) { $folder = Split-Path $present.Source } else { $folder = Join-Path $env:LOCALAPPDATA 'Programs\machine-lock' }
    }
    $program = Join-Path $folder 'machine-lock.exe'
    $work = Join-Path ([IO.Path]::GetTempPath()) "machine-lock-$([Guid]::NewGuid())"
    New-Item -ItemType Directory -Force $folder, $work | Out-Null
    try {
        foreach ($name in "$package.zip", 'SHA256SUMS') {
            $to = Join-Path $work $name
            if (Test-Path -LiteralPath $from) { Copy-Item (Join-Path $from $name) $to }
            else { Invoke-WebRequest -UseBasicParsing "$from/$name" -OutFile $to }
        }
        # Not with Get-FileHash and Expand-Archive: Windows PowerShell lacks both when PowerShell 7 started it.
        $sum = & $hash (Join-Path $work "$package.zip")
        $said = Get-Content (Join-Path $work 'SHA256SUMS') | Where-Object { $_ -match "[ *]$([Regex]::Escape($package)).zip$" }
        if (-not $said -or ($said -split ' ')[0] -ne $sum) { throw 'the package is not what the release says it is; nothing was installed' }
        Add-Type -AssemblyName System.IO.Compression.FileSystem
        [IO.Compression.ZipFile]::ExtractToDirectory((Join-Path $work "$package.zip"), $work)

        $unpacked = Join-Path $work "$package\machine-lock.exe"
        $new = & $unpacked --version
        if ($LASTEXITCODE -ne 0) { throw 'the new program does not run here; nothing was installed' }
        $old = if (Test-Path -LiteralPath $program) { try { & $program --version } catch { } }
        if (-not $old -and (Test-Path -LiteralPath $program)) { $old = 'a program that does not run' }
        if ($old -and (& $hash $program) -eq (& $hash $unpacked)) { "$new is the newest, in $folder" }
        else {
            # All that can take long or fail comes before the change itself, which is two names.
            $staged = Join-Path $folder "machine-lock.new-$([Guid]::NewGuid()).exe"
            $aside = Join-Path $folder "machine-lock.old-$([Guid]::NewGuid()).exe"
            try {
                Copy-Item $unpacked $staged
                # A program that runs can be renamed, but not replaced.
                $has = Test-Path -LiteralPath $program
                if ($has) { Move-Item -LiteralPath $program $aside }
                try { Move-Item -LiteralPath $staged $program }
                catch { if ($has) { Move-Item -LiteralPath $aside $program }; throw }
            }
            finally { Remove-Item -LiteralPath $staged -ErrorAction SilentlyContinue }
            # Those that have ended go now.
            Remove-Item (Join-Path $folder 'machine-lock.old-*.exe') -ErrorAction SilentlyContinue
            if ($old) { "$new replaces $($old -replace '^machine-lock ', ''), in $folder" } else { "$new is in $folder" }
        }
    }
    finally { Remove-Item -Recurse -Force $work -ErrorAction SilentlyContinue }

    if (($env:Path -split ';') -notcontains $folder) {
        if ($env:MACHINE_LOCK_BIN) { "Add $folder to your Path" }
        else {
            # Read and written as it is, because other entries can have variables in them.
            $key = [Microsoft.Win32.Registry]::CurrentUser.OpenSubKey('Environment', $true)
            $path = $key.GetValue('Path', '', 'DoNotExpandEnvironmentNames')
            if (($path -split ';') -notcontains $folder) {
                $key.SetValue('Path', (@($path.TrimEnd(';'), $folder) | Where-Object { $_ }) -join ';', 'ExpandString')
                # This tells the programs that run that something has changed.
                [Environment]::SetEnvironmentVariable('MACHINE_LOCK_INSTALLED', $null, 'User')
            }
            $env:Path += ";$folder"
            "$folder is on your Path now. Terminals and agents that run already have to be started again to see it."
        }
    }
    if (-not $old) { 'Then call `machine-lock setup` in a new terminal: it teaches Claude Code, Codex and Antigravity to use it.' }
}
