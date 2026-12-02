<#
.SYNOPSIS
    Runs the ANSA Linux build and native test workflows inside WSL 2.

.DESCRIPTION
    The Linux working copy is a real ext4 checkout under the WSL home
    directory. Every command except `shell` and `sync` first mirrors the
    current Windows working tree (including uncommitted changes) unless
    -NoSync is supplied. Windows and Linux use separate target directories.

.EXAMPLE
    pwsh -File scripts/wsl.ps1 sync
    pwsh -File scripts/wsl.ps1 build
    pwsh -File scripts/wsl.ps1 test
    pwsh -File scripts/wsl.ps1 x11-window-management
    pwsh -File scripts/wsl.ps1 desktop
#>
[CmdletBinding()]
param(
    [Parameter(Mandatory, Position = 0)]
    [ValidateSet('sync', 'build', 'fmt', 'clippy', 'test', 'workspace', 'x11-clipboard',
        'x11-window-management', 'x11-launcher', 'wayland', 'gui', 'gpui-startup', 'scripts', 'probe', 'desktop', 'shell', 'exec')]
    [string]$Command,

    [string]$Distro = 'Ubuntu-24.04',
    [string]$LinuxRoot = '/home/ansa/ansa-linux',
    [string]$RepoRoot = (Split-Path -Parent $PSScriptRoot),
    [switch]$NoSync,

    [Parameter(ValueFromRemainingArguments)]
    [string[]]$Rest = @()
)

$ErrorActionPreference = 'Stop'

function ConvertTo-WslPath {
    param([string]$Path)
    $full = (Resolve-Path -LiteralPath $Path).Path -replace '\\', '/'
    if ($full -match '^([A-Za-z]):/(.*)$') {
        return "/mnt/$($Matches[1].ToLowerInvariant())/$($Matches[2])"
    }
    throw "Cannot convert Windows path to a WSL path: $Path"
}

function Invoke-Wsl {
    param([string[]]$Arguments)
    & wsl.exe -d $Distro -u ansa -- @Arguments
    if ($LASTEXITCODE -ne 0) {
        Write-Error "wsl command failed with exit code $LASTEXITCODE" -ErrorAction Continue
        exit $LASTEXITCODE
    }
}

function Invoke-LinuxScript {
    param([string]$Script, [string[]]$Extra)
    $quoted = ($Extra | ForEach-Object { "'$_'" }) -join ' '
    $line = "cd '$LinuxRoot' && bash ./scripts/linux/$Script $quoted"
    Invoke-Wsl -Arguments @('bash', '-lc', $line)
}

$windowsRoot = (Resolve-Path -LiteralPath $RepoRoot).Path
$wslSource = ConvertTo-WslPath $windowsRoot

if (-not $NoSync -and $Command -ne 'shell') {
    if ($LinuxRoot -cne '/home/ansa/ansa-linux') {
        throw 'Synchronization is restricted to /home/ansa/ansa-linux. Use -NoSync for another checkout.'
    }
    if ($wslSource.Contains("'")) {
        throw 'The repository path cannot contain a single quote.'
    }
    Write-Host "Synchronizing $windowsRoot -> ${Distro}:$LinuxRoot"
    Invoke-Wsl -Arguments @('bash', '-lc', @"
set -eu
test "`$(realpath -m '$LinuxRoot')" = '$LinuxRoot'
mkdir -p '$LinuxRoot'
if [ -e '$LinuxRoot/.git' ] || [ -L '$LinuxRoot/.git' ]; then
    echo 'Refusing to sync into a Git checkout' >&2
    exit 1
fi
rsync -a --safe-links --delete --one-file-system --chmod=u+rwX \
    --exclude=target --exclude=node_modules --exclude=.git --exclude=.env --exclude='.env.*' \
    --exclude=.ssh --exclude=.gnupg --exclude=.aws --exclude=.azure --exclude=gcloud \
    --exclude=.netrc --exclude=.npmrc --exclude=.pypirc --exclude=credentials --exclude=secrets \
    --exclude='*.pem' --exclude='*.key' --exclude='*.pfx' --exclude='*.p12' \
    '$wslSource/' '$LinuxRoot/'
"@)
}

switch ($Command) {
    'sync' {
        Invoke-LinuxScript 'source-state.sh' @()
    }
    'build' { Invoke-LinuxScript 'build.sh' $Rest }
    'workspace' { Invoke-LinuxScript 'test-workspace.sh' $Rest }
    'test' { Invoke-LinuxScript 'test-workspace.sh' $Rest }
    'fmt' {
        Invoke-Wsl -Arguments @('bash', '-lc', "cd '$LinuxRoot' && cargo fmt --all -- --check")
    }
    'clippy' {
        Invoke-Wsl -Arguments @('bash', '-lc', "cd '$LinuxRoot' && cargo clippy --workspace --all-targets --locked -- -D warnings")
    }
    'x11-clipboard' { Invoke-LinuxScript 'test-x11-clipboard.sh' $Rest }
    'x11-window-management' { Invoke-LinuxScript 'test-x11-window-management.sh' $Rest }
    'x11-launcher' { Invoke-LinuxScript 'test-x11-launcher.sh' $Rest }
    'wayland' { Invoke-LinuxScript 'test-wayland.sh' $Rest }
    'gui' { Invoke-LinuxScript 'test-gui.sh' $Rest }
    'gpui-startup' { Invoke-LinuxScript 'test-gpui-startup.sh' $Rest }
    'scripts' { Invoke-LinuxScript 'test-scripts.sh' $Rest }
    'probe' { Invoke-LinuxScript 'probe.sh' $Rest }
    'desktop' {
        Invoke-Wsl -Arguments @('bash', '-lc', "cd '$LinuxRoot' && exec ./target/debug/ansa-desktop $($Rest -join ' ')")
    }
    'shell' {
        & wsl.exe -d $Distro -u ansa --cd $LinuxRoot
        exit $LASTEXITCODE
    }
    'exec' {
        Invoke-Wsl -Arguments @('bash', '-lc', "cd '$LinuxRoot' && $($Rest -join ' ')")
    }
}
