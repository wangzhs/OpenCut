param(
    [string]$ModelPath,
    [switch]$VerifyInstallation
)

$ErrorActionPreference = 'Stop'
$PSNativeCommandUseErrorActionPreference = $true

function Get-VerifiedDownload($Url, $Destination, $Sha256) {
    curl.exe --fail --location --retry 3 --silent --show-error --output $Destination $Url
    if ((Get-FileHash $Destination -Algorithm SHA256).Hash -ne $Sha256) {
        throw "SHA-256 mismatch: $Url"
    }
}

function Get-PackagingModel($LocalPath, $CachePath) {
    $sha256 = '1BE3A9B2063867B937E64E2EC7483364A79917E157FA98C5D94B5C1FFFEA987B'
    if ($LocalPath -or (Test-Path -LiteralPath $CachePath)) {
        $source = if ($LocalPath) { $LocalPath } else { $CachePath }
        if (!(Test-Path -LiteralPath $source -PathType Leaf)) {
            throw "找不到模型文件：$source"
        }
        $source = (Resolve-Path -LiteralPath $source).Path
        if ((Get-FileHash -LiteralPath $source -Algorithm SHA256).Hash -ne $sha256) {
            throw "模型校验失败，请换成完整的 Whisper Small 多语言模型 ggml-small.bin：$source"
        }
        return $source
    }

    New-Item -ItemType Directory -Force (Split-Path $CachePath -Parent) | Out-Null
    $partial = "$CachePath.download"
    try {
        Get-VerifiedDownload 'https://huggingface.co/ggerganov/whisper.cpp/resolve/main/ggml-small.bin?download=true' $partial $sha256
        Move-Item -LiteralPath $partial -Destination $CachePath
    } catch {
        throw "模型下载失败。可将已有的 ggml-small.bin 放到 $CachePath，或通过 -ModelPath 指定。$($_.Exception.Message)"
    } finally {
        if (Test-Path -LiteralPath $partial) { Remove-Item -LiteralPath $partial }
    }
    return $CachePath
}

$repo = (Resolve-Path "$PSScriptRoot/../../..").Path
$work = Join-Path $repo 'target/windows-installer'
$payload = Join-Path $work 'payload'
$ffmpegFolder = Join-Path $payload 'tools/ffmpeg'
$whisperFolder = Join-Path $payload 'tools/whisper'
$models = Join-Path $payload 'models'
$licenses = Join-Path $payload 'licenses'
$dist = Join-Path $work 'dist'
New-Item -ItemType Directory -Force $ffmpegFolder, $whisperFolder, $models, $licenses, $dist | Out-Null
Copy-Item "$repo/target/release/opencut-desktop.exe" "$payload/MagicMute.exe"
Copy-Item "$repo/LICENSE" "$licenses/OpenCut.txt"
$sourceModel = Get-PackagingModel $ModelPath (Join-Path $repo 'target/keyword-mute-model/ggml-small.bin')
$packedModel = Join-Path $models 'ggml-small.bin'
if ($sourceModel -ne $packedModel) {
    Copy-Item -LiteralPath $sourceModel -Destination $packedModel -Force
}

$ffmpegBuild = 'ffmpeg-n8.0.1-66-g27b8d1a017-win64-lgpl-8.0'
Get-VerifiedDownload "https://github.com/BtbN/FFmpeg-Builds/releases/download/autobuild-2026-02-28-12-59/$ffmpegBuild.zip" "$work/ffmpeg.zip" 'EF2B1179F226C7A953675623BFF13E38ECD806A425F6F229E44660ABDCD0C077'
Expand-Archive "$work/ffmpeg.zip" "$work/ffmpeg" -Force
foreach ($tool in @('ffmpeg', 'ffplay', 'ffprobe')) {
    Copy-Item "$work/ffmpeg/$ffmpegBuild/bin/$tool.exe" $ffmpegFolder
}
Get-ChildItem "$work/ffmpeg/$ffmpegBuild" -File | Copy-Item -Destination $licenses

$whisperVersion = 'v1.8.3'
Get-VerifiedDownload "https://github.com/ggml-org/whisper.cpp/releases/download/$whisperVersion/whisper-bin-x64.zip" "$work/whisper.zip" 'D824B1E37599F882B396E73F1EE0BFD5D0529F700314C48311DCBD00B803321D'
Expand-Archive "$work/whisper.zip" "$work/whisper" -Force
foreach ($file in @('whisper-cli.exe', 'whisper.dll', 'ggml.dll', 'ggml-base.dll', 'ggml-cpu.dll')) {
    Copy-Item "$work/whisper/Release/$file" $whisperFolder
}
# Whisper 1.8.3 reads narrow command-line arguments and filenames through the Windows code page.
mt.exe -nologo -manifest "$PSScriptRoot/whisper.manifest" "-outputresource:$whisperFolder/whisper-cli.exe;#1"
$vswhere = Join-Path ${env:ProgramFiles(x86)} 'Microsoft Visual Studio/Installer/vswhere.exe'
$visualStudio = & $vswhere -latest -products '*' -requires Microsoft.VisualStudio.Component.VC.Tools.x86.x64 -property installationPath
$crt = Get-ChildItem "$visualStudio/VC/Redist/MSVC/*/x64/Microsoft.VC143.CRT" -Directory |
    Sort-Object { [version]$_.Parent.Parent.Name } -Descending | Select-Object -First 1
if (!$crt) { throw 'MSVC runtime files were not found' }
Copy-Item "$($crt.FullName)/*.dll" $whisperFolder
curl.exe -fLsS --retry 3 "https://raw.githubusercontent.com/ggml-org/whisper.cpp/$whisperVersion/LICENSE" -o "$licenses/whisper.cpp.txt"
curl.exe -fLsS --retry 3 'https://raw.githubusercontent.com/openai/whisper/v20250625/LICENSE' -o "$licenses/Whisper-model.txt"
Copy-Item "$PSScriptRoot/third-party.txt" $licenses

Copy-Item "$PSScriptRoot/installer.nsi" $work
Copy-Item "$PSScriptRoot/magic-mute.ico" $work
$makeNsis = Join-Path ${env:ProgramFiles(x86)} 'NSIS/makensis.exe'
Push-Location $work
try {
    & $makeNsis /INPUTCHARSET UTF8 installer.nsi
} finally {
    Pop-Location
}

$installer = Join-Path $dist '魔法消音-安装包.exe'
$digest = (Get-FileHash $installer -Algorithm SHA256).Hash.ToLowerInvariant()
"$digest  $(Split-Path $installer -Leaf)" | Set-Content "$dist/SHA256SUMS.txt" -Encoding utf8

# Installation checks create and remove shortcuts in the current account.
if (!$VerifyInstallation) { return }

$install = Join-Path $work ('安装验证-' + [guid]::NewGuid().ToString('N'))
$shortcuts = @('DesktopDirectory', 'Programs') | ForEach-Object {
    Join-Path ([Environment]::GetFolderPath($_)) '魔法消音.lnk'
}
$installedApp = Join-Path $install 'MagicMute.exe'
$app = $null
try {
    # NSIS treats everything after /D= as the directory, including spaces.
    $result = Start-Process $installer -ArgumentList "/S /D=$install" -PassThru -Wait
    if ($result.ExitCode -ne 0) { throw "Installation failed ($($result.ExitCode))" }
    $shell = New-Object -ComObject WScript.Shell
    foreach ($path in $shortcuts) {
        if (!(Test-Path -LiteralPath $path -PathType Leaf)) { throw "Missing shortcut: $path" }
        $shortcut = $shell.CreateShortcut($path)
        if ($shortcut.TargetPath -ne $installedApp -or $shortcut.IconLocation -ne "$installedApp,0") {
            throw "Invalid shortcut target or icon: $path"
        }
    }
    $installedFfmpeg = Join-Path $install 'tools/ffmpeg'
    $installedWhisper = Join-Path $install 'tools/whisper/whisper-cli.exe'
    $installedModel = Join-Path $install 'models/ggml-small.bin'
    $clip = Join-Path $install '试听.wav'
    & "$installedFfmpeg/ffmpeg.exe" -v error -f lavfi -i 'sine=frequency=440:duration=2' -ar 16000 -ac 1 $clip
    & "$installedFfmpeg/ffprobe.exe" -v error -show_entries format=duration $clip
    & "$installedFfmpeg/ffplay.exe" -version | Out-Null
    & $installedWhisper -m $installedModel -f $clip -l zh -dtw small -ng -ojf -of "$install/转录" -np
    if (!(Test-Path "$install/转录.json")) { throw 'Whisper did not write the transcript' }
    Remove-Item $clip, "$install/转录.json"
    $env:PATH = "$installedFfmpeg;$env:PATH"
    Push-Location $repo
    try {
        cargo test --locked --release -p opencut-desktop synthetic_round_trip -- --ignored
    } finally {
        Pop-Location
    }
    $app = Start-Process $installedApp -PassThru
    for ($attempt = 0; $attempt -lt 30; $attempt++) {
        $app.Refresh()
        if ($app.HasExited -or $app.MainWindowHandle -ne 0) { break }
        Start-Sleep -Seconds 1
    }
    if ($app.HasExited -or $app.MainWindowHandle -eq 0) { throw 'The installed app did not open a window' }
} finally {
    if ($app -and !$app.HasExited) { Stop-Process -Id $app.Id -Force }
    if (Test-Path "$install/Uninstall.exe") {
        # _?= runs the uninstaller in place so the CI job can wait for it.
        $result = Start-Process "$install/Uninstall.exe" -ArgumentList "/S _?=$install" -PassThru -Wait
        if ($result.ExitCode -ne 0 -or (Test-Path $installedApp)) {
            throw 'Uninstall verification failed'
        }
        foreach ($path in $shortcuts) {
            if (Test-Path -LiteralPath $path) { throw "Shortcut remained after uninstall: $path" }
        }
    }
}
