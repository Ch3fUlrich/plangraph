# OmniRoute client-key resolution for apply.ps1 (the Windows twin of tools/autoos_gateway_key.py).
# Moved verbatim from AutoOS lib/windows/AutoOS.Install.psm1 (sha b778a652) when the OmniRoute
# setup moved to plangraph; only Write-AutoOSLine is a reduced local shim.

function Write-AutoOSLine {
    param([string]$Message, [string]$Level = 'info')
    if ($Level -eq 'error') { [Console]::Error.WriteLine($Message) } else { Write-Host $Message }
}

# ─── OmniRoute gateway key resolution (mirrors lib/linux/install.sh) ───
function Test-AutoOSLocalGateway {
    # The same rule as tools/autoos_gateway_key.py is_local_gateway (see its docstring): a plain
    # string parse, not [Uri], because [Uri] and urlparse read odd URLs differently and a local key
    # must never reach a remote gateway because they disagreed.
    param([string]$Url)
    if ([string]::IsNullOrEmpty($Url)) { return $true }
    $Url = $Url.Trim([char[]]@(32, 9, 10, 11, 12, 13))
    if ($Url.Length -eq 0) { return $false }
    foreach ($ch in $Url.ToCharArray()) {
        $code = [int]$ch
        if ($code -lt 0x21 -or $code -gt 0x7E -or $code -eq 92) { return $false }
    }
    $sep = $Url.IndexOf('://')
    if ($sep -lt 0) { return $false }
    $scheme = $Url.Substring(0, $sep)
    # only http and https name a gateway: file://127.0.0.1 and ftp://127.0.0.1 are not one
    if ($scheme -ne 'http' -and $scheme -ne 'https') { return $false }
    $rest = $Url.Substring($sep + 3)
    $cut = $rest.IndexOfAny([char[]]@('/', '?', '#'))
    if ($cut -ge 0) { $rest = $rest.Substring(0, $cut) }
    $at = $rest.LastIndexOf('@')
    $authority = if ($at -ge 0) { $rest.Substring($at + 1) } else { $rest }
    $bracketed = $false
    if ($authority.StartsWith('[')) {
        $end = $authority.IndexOf(']')
        if ($end -lt 0) { return $false }
        $gwHost = $authority.Substring(1, $end - 1)
        $tail = $authority.Substring($end + 1)
        $bracketed = $true
    } else {
        $colon = $authority.IndexOf(':')
        if ($colon -lt 0) { $gwHost = $authority; $tail = '' }
        else {
            $gwHost = $authority.Substring(0, $colon)
            $tail = $authority.Substring($colon)
            if ($tail.Substring(1).Contains(':')) { return $false }
        }
    }
    if ($tail.Length -gt 0) {
        if (-not $tail.StartsWith(':')) { return $false }
        $port = $tail.Substring(1)
        if ($port.Length -gt 0) {
            if ($port.Length -gt 5 -or $port -notmatch '^[0-9]+$' -or [int]$port -gt 65535) { return $false }
        }
    }
    $gwHost = $gwHost.ToLowerInvariant()
    if ($bracketed) { return ($gwHost -eq '::1') }
    return ($gwHost -eq '127.0.0.1' -or $gwHost -eq 'localhost')
}

function Get-AutoOSHostConfigPath {
    if ($env:AUTOOS_HOST_CONFIG) {
        $path = [Environment]::ExpandEnvironmentVariables($env:AUTOOS_HOST_CONFIG)
        # Expand leading ~ (parity with Python/bash)
        if ($path -like '~*') {
            $path = $env:USERPROFILE + $path.Substring(1)  # literal: a $ in the profile path is not a replacement token
        }
        return $path
    }
    if ([Environment]::OSVersion.Platform -eq 'Win32NT') {
        $base = $env:LOCALAPPDATA
        if (-not $base) { $base = "$env:USERPROFILE\AppData\Local" }
        return Join-Path $base 'autoos\host.yml'
    }
    $base = $env:XDG_CONFIG_HOME
    if (-not $base) { $base = "$env:HOME/.config" }
    return Join-Path $base 'autoos/host.yml'
}

function ConvertTo-AutoOSHostName {
    param([string]$Name)
    if ([string]::IsNullOrWhiteSpace($Name)) { return '' }
    $Name = $Name.Split('.')[0]
    $Name = $Name.ToLowerInvariant()
    $Name -replace '[^a-z0-9_]','_'
}

function Get-AutoOSHostName {
    # Order: 1) AUTOOS_HOST_NAME env, 2) host_name: from host.yml, 3) short hostname
    if ($env:AUTOOS_HOST_NAME) { return ConvertTo-AutoOSHostName $env:AUTOOS_HOST_NAME }
    $hostFile = Get-AutoOSHostConfigPath
    if (Test-Path -LiteralPath $hostFile) {
        foreach ($line in (Get-Content -LiteralPath $hostFile -Encoding utf8)) {
            $line = $line.Trim()
            if ($line -cmatch '^host_name\s*:\s*(.+)$') {
                $v = $Matches[1].Trim().Trim('"',"'")
                if ($v) { return ConvertTo-AutoOSHostName $v }
            }
        }
    }
    try { $fqdn = [System.Net.Dns]::GetHostName() } catch { $fqdn = 'localhost' }
    $normalized = ConvertTo-AutoOSHostName $fqdn
    Write-AutoOSNoticeOnce "AutoOS: using hostname '$normalized' for omniroute key field (set AUTOOS_HOST_NAME or host_name in $hostFile to override)"
    return $normalized
}

function Get-AutoOSClientKeyField {
    $gatewayUrl = $env:AUTOOS_OMNIROUTE_URL
    if (Test-AutoOSLocalGateway $gatewayUrl) {
        return "omniroute_$(Get-AutoOSHostName)"
    } else {
        return 'omniroute_server'
    }
}

function ConvertFrom-AutoOSKeyValue {
    # Mirrors tools/keys_file.py parse_value: a quoted value is what sits between the quotes,
    # an unquoted one is cut at the first space-or-tab followed by '#', then right-trimmed.
    param([string]$Raw)
    if (-not $Raw) { return '' }
    $first = $Raw[0]
    if ($first -eq '"' -or $first -eq "'") {
        $end = $Raw.IndexOf($first, 1)
        if ($end -gt 0) { return $Raw.Substring(1, $end - 1) }
        return $Raw.Substring(1)
    }
    $cut = -1
    for ($k = 0; $k -lt $Raw.Length - 1; $k++) {
        if (($Raw[$k] -eq ' ' -or $Raw[$k] -eq [char]9) -and $Raw[$k + 1] -eq '#') { $cut = $k; break }
    }
    if ($cut -ge 0) { $Raw = $Raw.Substring(0, $cut + 1) }
    return $Raw.TrimEnd()
}

function Read-AutoOSKeyMap {
    # Mirrors tools/keys_file.py read_keys: name=value and name: value, names keep their case,
    # empty values and values containing REPLACE are skipped, the first filled-in value wins.
    param([string]$Path)
    $map = New-Object 'System.Collections.Generic.Dictionary[string,string]'
    if (-not $Path -or -not (Test-Path -LiteralPath $Path)) { return $map }
    foreach ($raw in (Get-Content -LiteralPath $Path -Encoding utf8)) {
        $row = $raw.Trim()
        if ($row.Length -eq 0 -or $row.StartsWith('#')) { continue }
        $eq = $row.IndexOf('='); $colon = $row.IndexOf(':')
        if ($eq -lt 0 -and $colon -lt 0) { continue }
        $cut = if ($colon -lt 0) { $eq } elseif ($eq -lt 0) { $colon } else { [Math]::Min($eq, $colon) }
        $name = $row.Substring(0, $cut).Trim()
        $rawVal = $row.Substring($cut + 1).Trim()
        if (-not $name -or -not $rawVal) { continue }
        $value = ConvertFrom-AutoOSKeyValue $rawVal
        if ($value -and -not $value.Contains('REPLACE') -and -not $map.ContainsKey($name)) {
            $map[$name] = $value
        }
    }
    return $map
}

function Get-AutoOSKeyValue {
    # Exact-name lookup, like `tools/keys_file.py <file> <name>`. Returns '' when the file or key is missing.
    param([string]$Path, [string]$Name)
    $map = Read-AutoOSKeyMap $Path
    if ($Name -and $map.ContainsKey($Name)) { return $map[$Name] }
    return ''
}

function Find-AutoOSKey {
    # Case-insensitive lookup, like tools/autoos_gateway_key.py resolve_client_key.
    param($Map, [string]$Name)
    foreach ($k in $Map.Keys) { if ($k -ieq $Name) { return $Map[$k] } }
    return ''
}

function Write-AutoOSNoticeOnce {
    # A notice prints once per session, like the Python resolver, even when two callers resolve.
    param([string]$Message)
    if (-not (Get-Variable -Name AutoOSNoticed -Scope Script -ErrorAction SilentlyContinue)) { $script:AutoOSNoticed = @{} }
    if ($script:AutoOSNoticed.ContainsKey($Message)) { return }
    $script:AutoOSNoticed[$Message] = $true
    Write-AutoOSLine $Message
}

function Get-AutoOSClientKey {
    # -Optional: a missing key returns $null without a message (callers that treat the key as optional)
    param([string]$KeysFile, [switch]$Optional)
    # 1. Explicit env always wins
    if (-not [string]::IsNullOrWhiteSpace($env:AUTOOS_OMNIROUTE_KEY)) {
        return $env:AUTOOS_OMNIROUTE_KEY
    }
    $field = Get-AutoOSClientKeyField
    $isLocal = Test-AutoOSLocalGateway $env:AUTOOS_OMNIROUTE_URL
    $map = Read-AutoOSKeyMap $KeysFile
    # 2. New field
    $key = Find-AutoOSKey $map $field
    if (-not [string]::IsNullOrWhiteSpace($key)) { return $key }
    # 3. Legacy fallback (one release, read-only)
    $legacyField = if ($isLocal) { 'omniroute' } else { "omniroute_client_$(Get-AutoOSHostName)" }
    $legacyKey = Find-AutoOSKey $map $legacyField
    if (-not [string]::IsNullOrWhiteSpace($legacyKey)) {
        Write-AutoOSNoticeOnce "api-keys.yml: '$legacyField' is deprecated, rename it to '$field'"
        return $legacyKey
    }
    # 4. Missing - clear error
    if ($Optional) { return $null }
    $context = if ($isLocal) { 'a local gateway' } else { 'a non-local gateway' }
    $hostFile = Get-AutoOSHostConfigPath
    Write-AutoOSLine "No OmniRoute client key for $context. Expected field '$field' in $KeysFile (or set AUTOOS_OMNIROUTE_KEY). Host name from AUTOOS_HOST_NAME or $hostFile (host_name:), falling back to short hostname." -Level error
    return $null
}


Export-ModuleMember -Function Get-AutoOSClientKey, Get-AutoOSClientKeyField, Test-AutoOSLocalGateway, Get-AutoOSHostName
