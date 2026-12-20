[CmdletBinding()]
param(
    [ValidateSet('none', 'patch', 'minor', 'major')]
    [string]$Bump = 'none',

    [string]$Notes,

    [string]$NotesFile,

    [switch]$SkipTests,

    [switch]$DryRun
)

$ErrorActionPreference = 'Stop'
try {
    [Net.ServicePointManager]::SecurityProtocol = [Net.SecurityProtocolType]::Tls12
} catch {
}
$root = Split-Path -Parent $PSScriptRoot

$notesFilePath = $null
if ($NotesFile) {
    $notesFilePath = (Resolve-Path -LiteralPath $NotesFile).Path
}

function Write-Step {
    param([string]$Message)
    Write-Host ''
    Write-Host "== $Message =="
}

function Invoke-External {
    param(
        [Parameter(Mandatory = $true)][string]$FilePath,
        [string[]]$Arguments = @()
    )
    $previous = $ErrorActionPreference
    $ErrorActionPreference = 'Continue'
    try {
        & $FilePath @Arguments
        $exitCode = $LASTEXITCODE
    } finally {
        $ErrorActionPreference = $previous
    }
    if ($exitCode -ne 0) {
        throw "$FilePath $($Arguments -join ' ') failed with exit code $exitCode"
    }
}

function Invoke-ExternalCapture {
    param(
        [Parameter(Mandatory = $true)][string]$FilePath,
        [string[]]$Arguments = @()
    )
    $previous = $ErrorActionPreference
    $ErrorActionPreference = 'Continue'
    try {
        $output = & $FilePath @Arguments 2>&1
        $exitCode = $LASTEXITCODE
    } finally {
        $ErrorActionPreference = $previous
    }
    if ($exitCode -ne 0) {
        $text = ($output | ForEach-Object { "$_" }) -join "`n"
        throw "$FilePath $($Arguments -join ' ') failed with exit code $exitCode`n$text"
    }
    return @($output | ForEach-Object { "$_" })
}

function Get-WorkspaceVersion {
    param([string]$ManifestPath)
    $text = [System.IO.File]::ReadAllText($ManifestPath)
    $start = $text.IndexOf('[workspace.package]')
    if ($start -lt 0) {
        throw "Could not find [workspace.package] in $ManifestPath"
    }
    $next = $text.IndexOf("`n[", $start + 1)
    if ($next -lt 0) {
        $next = $text.Length
    }
    $section = $text.Substring($start, $next - $start)
    $match = [regex]::Match($section, '(?m)^\s*version\s*=\s*"([^"]+)"')
    if (-not $match.Success) {
        throw "Could not find the workspace version in $ManifestPath"
    }
    return $match.Groups[1].Value
}

function Set-WorkspaceVersion {
    param(
        [string]$ManifestPath,
        [string]$NewVersion
    )
    $text = [System.IO.File]::ReadAllText($ManifestPath)
    $start = $text.IndexOf('[workspace.package]')
    if ($start -lt 0) {
        throw "Could not find [workspace.package] in $ManifestPath"
    }
    $next = $text.IndexOf("`n[", $start + 1)
    if ($next -lt 0) {
        $next = $text.Length
    }
    $section = $text.Substring($start, $next - $start)
    $updated = [regex]::Replace($section, '(?m)^(\s*version\s*=\s*")[^"]+(")', {
        param($match)
        return $match.Groups[1].Value + $NewVersion + $match.Groups[2].Value
    })
    if ($updated -eq $section) {
        throw "The workspace version line was not updated in $ManifestPath"
    }
    $text = $text.Substring(0, $start) + $updated + $text.Substring($next)
    [System.IO.File]::WriteAllText($ManifestPath, $text, (New-Object System.Text.UTF8Encoding($false)))
}

function Get-NextVersion {
    param(
        [string]$Version,
        [string]$Kind
    )
    if ($Version -notmatch '^\d+\.\d+\.\d+$') {
        throw "Automatic bumps require an X.Y.Z version (current: $Version)"
    }
    $parts = $Version -split '\.'
    $major = [int]$parts[0]
    $minor = [int]$parts[1]
    $patch = [int]$parts[2]
    switch ($Kind) {
        'patch' { $patch += 1 }
        'minor' { $minor += 1; $patch = 0 }
        'major' { $major += 1; $minor = 0; $patch = 0 }
        default { throw "Unknown bump kind '$Kind'" }
    }
    return "$major.$minor.$patch"
}

function Get-GitHubRepo {
    param([string]$RemoteUrl)
    $url = $RemoteUrl.Trim()
    $match = [regex]::Match($url, 'github\.com[:/](?<owner>[^/]+)/(?<repo>[^/]+?)(?:\.git)?$')
    if (-not $match.Success) {
        throw "Could not parse a GitHub repository from origin URL '$url'"
    }
    return "$($match.Groups['owner'].Value)/$($match.Groups['repo'].Value)"
}

function Get-GitHubToken {
    if (-not [string]::IsNullOrWhiteSpace($env:GITHUB_TOKEN)) {
        return $env:GITHUB_TOKEN.Trim()
    }
    if (-not [string]::IsNullOrWhiteSpace($env:GH_TOKEN)) {
        return $env:GH_TOKEN.Trim()
    }
    $previous = $ErrorActionPreference
    $ErrorActionPreference = 'Continue'
    try {
        $output = "protocol=https`nhost=github.com`n`n" | & git credential fill 2>$null
        $exitCode = $LASTEXITCODE
    } finally {
        $ErrorActionPreference = $previous
    }
    if ($exitCode -ne 0) {
        throw 'git credential fill failed; sign in with Git Credential Manager or set GITHUB_TOKEN.'
    }
    $passwordLine = @($output) | Where-Object { $_ -like 'password=*' } | Select-Object -First 1
    if (-not $passwordLine) {
        throw 'No GitHub token found; sign in with Git Credential Manager or set GITHUB_TOKEN/GH_TOKEN.'
    }
    return $passwordLine.Substring('password='.Length)
}

function Get-HttpStatusCode {
    param($ErrorRecord)
    try {
        $response = $ErrorRecord.Exception.Response
        if ($null -eq $response) {
            return 0
        }
        try {
            return [int]$response.StatusCode
        } catch {
        }
        try {
            return [int]$response.StatusCode.value__
        } catch {
        }
    } catch {
    }
    return 0
}

function Get-ReleaseNotes {
    param(
        [string]$Version,
        [string]$Tag,
        [array]$Assets,
        [string]$CustomNotes,
        [string]$CustomNotesPath
    )
    $assetLines = $Assets | ForEach-Object { "- ``$($_.Name)`` - $($_.Description)" }
    $assetSection = "## Assets`n`n" + ($assetLines -join "`n")
    if (-not [string]::IsNullOrWhiteSpace($CustomNotes)) {
        return $CustomNotes.Trim() + "`n`n" + $assetSection
    }
    if ($CustomNotesPath) {
        $custom = [System.IO.File]::ReadAllText($CustomNotesPath).Trim()
        return $custom + "`n`n" + $assetSection
    }
    $previousTag = ''
    try {
        $described = Invoke-ExternalCapture git @('describe', '--tags', '--abbrev=0', '--exclude', $Tag, 'HEAD')
        $previousTag = (($described | Where-Object { $_.Trim() -ne '' } | Select-Object -First 1) + '').Trim()
    } catch {
        $previousTag = ''
    }
    $range = if ($previousTag) { "$previousTag..HEAD" } else { 'HEAD' }
    $commits = @()
    try {
        $commits = Invoke-ExternalCapture git @('log', '--pretty=format:- %s (%h)', $range)
    } catch {
        $commits = @()
    }
    $commits = @($commits | Where-Object {
        $_.Trim() -ne '' -and $_ -notmatch '^- Bump version to '
    })
    if ($commits.Count -eq 0) {
        return "UltimateSearch $Tag`n`n" + $assetSection
    }
    return "## Changes`n`n" + ($commits -join "`n") + "`n`n" + $assetSection
}

function Get-StatusEntries {
    $lines = Invoke-ExternalCapture git @('status', '--porcelain')
    $entries = @()
    foreach ($line in $lines) {
        if ([string]::IsNullOrWhiteSpace($line) -or $line.Length -lt 4) {
            continue
        }
        $path = $line.Substring(3).Trim()
        if ($path.StartsWith('"') -and $path.EndsWith('"')) {
            $path = $path.Substring(1, $path.Length - 2)
        }
        if ($path -match ' -> ') {
            $path = ($path -split ' -> ')[-1].Trim()
        }
        $entries += [pscustomobject]@{
            Line = $line
            Path = $path
            Staged = ($line[0] -ne ' ' -and $line[0] -ne '?')
            Untracked = ($line.StartsWith('??'))
        }
    }
    return $entries
}

function Get-LocalTagCommit {
    param([string]$Tag)
    $names = @(Invoke-ExternalCapture git @('tag', '--list', $Tag) | Where-Object { $_.Trim() -ne '' })
    if ($names.Count -eq 0) {
        return $null
    }
    $commit = (Invoke-ExternalCapture git @('rev-parse', "$Tag^{commit}") | Where-Object { $_.Trim() -ne '' } | Select-Object -First 1)
    return ($commit + '').Trim()
}

function Get-RemoteTagCommit {
    param([string]$Tag)
    $tagLines = @(Invoke-ExternalCapture git @('ls-remote', '--tags', 'origin', "refs/tags/$Tag") | Where-Object { $_.Trim() -ne '' })
    if ($tagLines.Count -eq 0) {
        return $null
    }
    $peeledLines = @()
    try {
        $peeledLines = @(Invoke-ExternalCapture git @('ls-remote', '--tags', 'origin', "refs/tags/$Tag^{}") | Where-Object { $_.Trim() -ne '' })
    } catch {
        $peeledLines = @()
    }
    $source = $tagLines
    if ($peeledLines.Count -gt 0) {
        $source = $peeledLines
    }
    $line = ($source | Select-Object -First 1)
    if ($line -match '^([0-9a-fA-F]{40})\s+') {
        return $Matches[1]
    }
    return $null
}

Push-Location $root
try {
    Write-Step 'Checking tools and version'
    $git = Get-Command git -ErrorAction SilentlyContinue
    if (-not $git) {
        throw 'git was not found on PATH.'
    }
    $cargo = Get-Command cargo -ErrorAction SilentlyContinue
    if (-not $cargo) {
        $cargoDir = Join-Path $env:USERPROFILE '.cargo\bin'
        if (Test-Path (Join-Path $cargoDir 'cargo.exe')) {
            $env:Path = "$cargoDir;$env:Path"
            $cargo = Get-Command cargo -ErrorAction SilentlyContinue
        }
    }
    if (-not $cargo) {
        throw 'cargo was not found. Install the Rust MSVC toolchain first.'
    }

    $manifestPath = Join-Path $root 'Cargo.toml'
    $buildScript = Join-Path $root 'scripts\build-dist.ps1'
    if (-not (Test-Path -LiteralPath $buildScript)) {
        throw "Build script not found: $buildScript"
    }
    $currentVersion = Get-WorkspaceVersion $manifestPath
    $targetVersion = if ($Bump -eq 'none') { $currentVersion } else { Get-NextVersion $currentVersion $Bump }
    $tag = "v$targetVersion"
    Write-Host "Current version: $currentVersion"
    Write-Host "Target version:  $targetVersion ($tag)"

    $assets = @(
        [pscustomobject]@{ Name = 'UltimateSearch.exe'; Path = (Join-Path $root 'dist\UltimateSearch.exe'); Description = 'Standalone Windows application' },
        [pscustomobject]@{ Name = 'rg_tc.wdx64'; Path = (Join-Path $root 'dist\rg_tc.wdx64'); Description = '64-bit Total Commander content plugin' },
        [pscustomobject]@{ Name = 'rg_tc.ini'; Path = (Join-Path $root 'dist\rg_tc.ini'); Description = 'Plugin pattern sidecar' },
        [pscustomobject]@{ Name = 'UltimateSearch.ini'; Path = (Join-Path $root 'dist\UltimateSearch.ini'); Description = 'Optional editor command configuration' },
        [pscustomobject]@{ Name = 'usercmd-ultimate-search.ini'; Path = (Join-Path $root 'dist\usercmd-ultimate-search.ini'); Description = 'Sample Total Commander user command' },
        [pscustomobject]@{ Name = 'THIRD-PARTY-NOTICES.md'; Path = (Join-Path $root 'dist\THIRD-PARTY-NOTICES.md'); Description = 'Bundled theme sources and license texts' },
        [pscustomobject]@{ Name = 'README.md'; Path = (Join-Path $root 'README.md'); Description = 'Project readme' },
        [pscustomobject]@{ Name = 'LICENSE'; Path = (Join-Path $root 'LICENSE'); Description = 'Project license' }
    )

    Write-Step 'Checking git state'
    $branch = ((Invoke-ExternalCapture git @('rev-parse', '--abbrev-ref', 'HEAD') | Where-Object { $_.Trim() -ne '' } | Select-Object -First 1) + '').Trim()
    if ($branch -ne 'main') {
        throw "Publishing must run from the main branch (current: $branch)."
    }
    $staged = @(Invoke-ExternalCapture git @('diff', '--cached', '--name-only') | Where-Object { $_.Trim() -ne '' })
    if ($staged.Count -gt 0) {
        throw "Staged changes are present. Commit or unstage them before publishing:`n$($staged -join "`n")"
    }
    $allowedDirty = @('docs/ultimate-search.png', 'icon.png')
    $blocking = @()
    foreach ($entry in @(Get-StatusEntries)) {
        if ($allowedDirty -contains $entry.Path) {
            continue
        }
        if ($entry.Path -eq 'scripts/publish-release.ps1' -and $entry.Untracked) {
            continue
        }
        $blocking += $entry.Line
    }
    if ($blocking.Count -gt 0) {
        throw "Working tree has uncommitted changes. Commit or stash them first:`n$($blocking -join "`n")"
    }

    Invoke-External git @('fetch', 'origin', '--tags', '--prune')
    $origin = ((Invoke-ExternalCapture git @('remote', 'get-url', 'origin') | Where-Object { $_.Trim() -ne '' } | Select-Object -First 1) + '').Trim()
    $repo = Get-GitHubRepo $origin
    Write-Host "Repository: $repo"

    $behindText = ((Invoke-ExternalCapture git @('rev-list', '--count', 'HEAD..origin/main') | Where-Object { $_.Trim() -ne '' } | Select-Object -First 1) + '').Trim()
    $behind = if ($behindText) { [int]$behindText } else { 0 }
    if ($behind -gt 0) {
        throw "Local main is behind origin/main by $behind commit(s). Pull or rebase first."
    }

    Write-Step "Checking tag $tag"
    $headCommit = ((Invoke-ExternalCapture git @('rev-parse', 'HEAD') | Where-Object { $_.Trim() -ne '' } | Select-Object -First 1) + '').Trim()
    $localTagCommit = Get-LocalTagCommit $tag
    $remoteTagCommit = Get-RemoteTagCommit $tag
    if ($Bump -ne 'none') {
        if ($localTagCommit) {
            throw "Local tag $tag already exists; cannot publish a bumped version with an existing tag."
        }
        if ($remoteTagCommit) {
            throw "Remote tag $tag already exists; cannot publish a bumped version with an existing tag."
        }
    } else {
        if ($localTagCommit -and $localTagCommit -ne $headCommit) {
            throw "Local tag $tag points to $localTagCommit, not HEAD ($headCommit). Bump the version first."
        }
        if ($remoteTagCommit -and $remoteTagCommit -ne $headCommit) {
            throw "Remote tag $tag points to $remoteTagCommit, not HEAD ($headCommit). Bump the version first."
        }
    }
    if ($remoteTagCommit) {
        Write-Host "Remote tag $tag already points at HEAD; the existing release/assets will be updated."
    }

    if ($DryRun) {
        Write-Step 'Dry run'
        Write-Host "Would bump Cargo.toml: $($Bump -ne 'none')"
        Write-Host "Would run tests: $(-not $SkipTests)"
        Write-Host 'Would build with scripts\build-dist.ps1'
        if ($Bump -ne 'none') {
            Write-Host "Would commit 'Bump version to $targetVersion'"
        }
        Write-Host "Would push main and tag $tag to $repo"
        Write-Host "Would create/update the GitHub release and upload: $((($assets | ForEach-Object { $_.Name }) -join ', '))"
        Write-Host ''
        Write-Host '--- Release notes preview ---'
        Write-Host (Get-ReleaseNotes -Version $targetVersion -Tag $tag -Assets $assets -CustomNotes $Notes -CustomNotesPath $notesFilePath)
        return
    }

    if ($Bump -ne 'none') {
        Write-Step "Bumping Cargo.toml to $targetVersion"
        Set-WorkspaceVersion $manifestPath $targetVersion
    }

    if ($SkipTests) {
        Write-Step 'Skipping tests (-SkipTests)'
    } else {
        Write-Step 'Running tests'
        Invoke-External 'cargo' @('test', '--workspace', '--no-fail-fast')
    }

    Write-Step 'Building distribution'
    Invoke-External 'powershell.exe' @('-NoProfile', '-ExecutionPolicy', 'Bypass', '-File', $buildScript)

    Write-Step 'Verifying artifacts'
    foreach ($asset in $assets) {
        if (-not (Test-Path -LiteralPath $asset.Path)) {
            throw "Missing expected artifact: $($asset.Path)"
        }
    }
    $builtVersion = (Get-Item (Join-Path $root 'dist\UltimateSearch.exe')).VersionInfo.ProductVersion
    if ($builtVersion -ne $targetVersion) {
        throw "Built executable version is '$builtVersion', expected '$targetVersion'."
    }
    $expectedChanges = @()
    if ($Bump -ne 'none') {
        $expectedChanges = @('Cargo.toml', 'Cargo.lock')
    }
    $unexpected = @()
    foreach ($entry in @(Get-StatusEntries)) {
        if ($allowedDirty -contains $entry.Path) {
            continue
        }
        if ($entry.Path -eq 'scripts/publish-release.ps1' -and $entry.Untracked) {
            continue
        }
        if ($expectedChanges -contains $entry.Path) {
            continue
        }
        $unexpected += $entry.Line
    }
    if ($unexpected.Count -gt 0) {
        throw "The working tree changed unexpectedly during the build:`n$($unexpected -join "`n")"
    }
    if ($Bump -ne 'none') {
        Write-Step "Committing version bump to $targetVersion"
        Invoke-External git @('add', '--', 'Cargo.toml', 'Cargo.lock')
        Invoke-External git @('commit', '-m', "Bump version to $targetVersion")
    }

    Write-Step "Tagging $tag and pushing"
    $headCommit = ((Invoke-ExternalCapture git @('rev-parse', 'HEAD') | Where-Object { $_.Trim() -ne '' } | Select-Object -First 1) + '').Trim()
    $localTagCommit = Get-LocalTagCommit $tag
    if ($localTagCommit -and $localTagCommit -ne $headCommit) {
        throw "Local tag $tag points to $localTagCommit, not HEAD ($headCommit)."
    }
    if (-not $localTagCommit) {
        Invoke-External git @('tag', '-a', $tag, '-m', "UltimateSearch $tag")
    }
    Invoke-External git @('push', 'origin', 'main')
    if (-not $remoteTagCommit) {
        Invoke-External git @('push', 'origin', "refs/tags/$tag")
    }

    Write-Step 'Publishing GitHub release'
    $releaseNotes = Get-ReleaseNotes -Version $targetVersion -Tag $tag -Assets $assets -CustomNotes $Notes -CustomNotesPath $notesFilePath
    $token = Get-GitHubToken
    $headers = @{
        Authorization = "Bearer $token"
        Accept = 'application/vnd.github+json'
        'X-GitHub-Api-Version' = '2022-11-28'
        'User-Agent' = 'UltimateSearch-release-script'
    }
    $releaseUri = "https://api.github.com/repos/$repo/releases/tags/$tag"
    $release = $null
    $existingAssets = @()
    try {
        $release = Invoke-RestMethod -Uri $releaseUri -Headers $headers -Method Get -TimeoutSec 30 -ErrorAction Stop
        $existingAssets = @($release.assets)
        Write-Host "Existing release found: $($release.html_url)"
    } catch {
        if ((Get-HttpStatusCode $_) -ne 404) {
            throw
        }
        $release = $null
    }

    $payload = @{
        name = "UltimateSearch $tag"
        body = $releaseNotes
        draft = $false
        prerelease = $false
    }
    if ($null -eq $release) {
        $payload.tag_name = $tag
        $payload.target_commitish = 'main'
        $payload.generate_release_notes = $false
        $payloadBytes = [System.Text.Encoding]::UTF8.GetBytes(($payload | ConvertTo-Json -Depth 8))
        $release = Invoke-RestMethod -Uri "https://api.github.com/repos/$repo/releases" -Headers $headers -Method Post -Body $payloadBytes -ContentType 'application/json; charset=utf-8' -TimeoutSec 60 -ErrorAction Stop
        Write-Host "Created release: $($release.html_url)"
    } else {
        $payloadBytes = [System.Text.Encoding]::UTF8.GetBytes(($payload | ConvertTo-Json -Depth 8))
        $release = Invoke-RestMethod -Uri "https://api.github.com/repos/$repo/releases/$($release.id)" -Headers $headers -Method Patch -Body $payloadBytes -ContentType 'application/json; charset=utf-8' -TimeoutSec 60 -ErrorAction Stop
        Write-Host "Updated release: $($release.html_url)"
    }

    $uploadBase = ($release.upload_url -replace '\{\?name,label\}', '')
    foreach ($asset in $assets) {
        $existing = $existingAssets | Where-Object { $_.name -eq $asset.Name } | Select-Object -First 1
        if ($existing) {
            Invoke-RestMethod -Uri "https://api.github.com/repos/$repo/releases/assets/$($existing.id)" -Headers $headers -Method Delete -TimeoutSec 60 -ErrorAction Stop | Out-Null
            Write-Host "Replacing existing asset $($asset.Name)"
        }
        $uploadUri = "${uploadBase}?name=$([uri]::EscapeDataString($asset.Name))"
        Invoke-RestMethod -Uri $uploadUri -Headers $headers -Method Post -InFile $asset.Path -ContentType 'application/octet-stream' -TimeoutSec 300 -ErrorAction Stop | Out-Null
        Write-Host "Uploaded $($asset.Name)"
    }

    $final = Invoke-RestMethod -Uri $releaseUri -Headers $headers -Method Get -TimeoutSec 30 -ErrorAction Stop
    Write-Host ''
    Write-Host "Published $($final.html_url)"
    Write-Host "Assets: $((($final.assets | Sort-Object name | ForEach-Object { $_.name }) -join ', '))"
} finally {
    Pop-Location
}
