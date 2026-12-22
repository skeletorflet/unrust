<#
.SYNOPSIS
  Sanitize a raw enumeration dump into the committed regression fixture.
.DESCRIPTION
  Record -> sanitize -> replay: `examples/enum_dump.rs` records what this
  machine's registry exposes today; this script removes machine/user-specific
  profile paths so the result can be committed as `fixtures/enumeration.json`
  and replayed on any machine.

  Replacements (case-insensitive, applied to the raw JSON text):
    * `C:\Users\<$env:USERNAME>\`            -> `%USERPROFILE%\`
    * the profile root with no trailing `\`  -> `%USERPROFILE%`
    * any remaining `C:\Users\<other>\...`   -> `%USERPROFILE%\...`
  The JSON file stores each path separator doubled (`C:\\Users\\...`), so
  every pattern is applied in both JSON-escaped (`\\`) and plain (`\`) form,
  plus a forward-slash (`C:/Users/...`) form. Replacements are emitted via
  MatchEvaluator scriptblocks so `%USERPROFILE%` and backslashes in the
  replacement are treated literally (no regex-substitution surprises), and
  quoting inside uninstall strings is untouched: only the path prefix inside
  the existing quotes changes.

  The sanitized text is validated with ConvertFrom-Json and its entry count
  is printed before anything is written.
.PARAMETER InputPath
  Raw dump produced by enum_dump. Default: `$env:TEMP\enum-raw.json`.
.PARAMETER OutputPath
  Sanitized fixture to write. Default: `enumeration.json` next to this script.
.EXAMPLE
  cargo run -q -p unrust-registry --example enum_dump |
    Out-File -Encoding utf8 $env:TEMP\enum-raw.json
  .\fixtures\sanitize-fixtures.ps1
#>

[CmdletBinding()]
param(
    [string]$InputPath = (Join-Path $env:TEMP 'enum-raw.json'),
    [string]$OutputPath = (Join-Path $PSScriptRoot 'enumeration.json')
)

$ErrorActionPreference = 'Stop'

if (-not $env:USERNAME) { throw 'USERNAME environment variable is not set.' }
if (-not (Test-Path -LiteralPath $InputPath)) {
    throw "Input not found: $InputPath (record it first with enum_dump; see file header)"
}

$text = Get-Content -Raw -LiteralPath $InputPath
$user = [regex]::Escape($env:USERNAME)

$evaluators = @{
    JsonDir = { param($m) '%USERPROFILE%\\' }   # literal two backslashes in JSON text
    JsonRoot = { param($m) '%USERPROFILE%' }
    PlainDir = { param($m) '%USERPROFILE%\' }   # literal single backslash
    PlainRoot = { param($m) '%USERPROFILE%' }
    FwdDir = { param($m) '%USERPROFILE%/' }
    FwdRoot = { param($m) '%USERPROFILE%' }
}

# Ordered passes: username-specific (trailing separator, then bare root),
# then generic remaining profile paths, each in JSON-escaped / plain /
# forward-slash form. Patterns are single-quoted so backslashes are literal
# regex escapes: '\\\\' matches the two backslash characters of a
# JSON-escaped separator in the file, '\\' matches one plain separator.
$passes = @(
    @{ Name = 'json-escaped user dir';   Pattern = "(?i)C:\\\\Users\\\\$user\\\\";            Eval = $evaluators.JsonDir }
    @{ Name = 'json-escaped user root';  Pattern = "(?i)C:\\\\Users\\\\$user(?=`"|\s|$)";    Eval = $evaluators.JsonRoot }
    @{ Name = 'plain user dir';          Pattern = "(?i)C:\\Users\\$user\\";                  Eval = $evaluators.PlainDir }
    @{ Name = 'plain user root';         Pattern = "(?i)C:\\Users\\$user(?=`"|\s|$)";         Eval = $evaluators.PlainRoot }
    @{ Name = 'forward-slash user dir';  Pattern = "(?i)C:/Users/$user/";                     Eval = $evaluators.FwdDir }
    @{ Name = 'forward-slash user root'; Pattern = "(?i)C:/Users/$user(?=`"|\s|$)";           Eval = $evaluators.FwdRoot }
    @{ Name = 'generic json-escaped dir'; Pattern = '(?i)C:\\\\Users\\\\[^\\]+\\\\';          Eval = $evaluators.JsonDir }
    @{ Name = 'generic plain dir';        Pattern = '(?i)C:\\Users\\[^\\\s`"]+\\';            Eval = $evaluators.PlainDir }
    @{ Name = 'generic forward-slash dir'; Pattern = '(?i)C:/Users/[^/\s`"]+/';               Eval = $evaluators.FwdDir }
)

$total = 0
foreach ($pass in $passes) {
    $count = [regex]::Matches($text, $pass.Pattern).Count
    if ($count -gt 0) {
        $text = [regex]::Replace($text, $pass.Pattern, [System.Text.RegularExpressions.MatchEvaluator]$pass.Eval)
        $total += $count
        Write-Output ("replaced {0,3}  ({1})" -f $count, $pass.Name)
    }
}

# Validate before writing: the sanitized fixture must parse as JSON.
$parsed = $text | ConvertFrom-Json
$entryCount = @($parsed).Count

# Fail loudly if a profile path for this user somehow survived (any separator form).
$survivorPatterns = @(
    "(?i)C:\\\\Users\\\\$user\\\\"
    "(?i)C:\\Users\\$user\\"
    "(?i)C:/Users/$user/"
)
foreach ($pat in $survivorPatterns) {
    if ([regex]::IsMatch($text, $pat)) {
        throw "Sanitization incomplete: a $env:USERNAME profile path remains in the output."
    }
}

$parent = Split-Path -Parent $OutputPath
if ($parent -and -not (Test-Path -LiteralPath $parent)) {
    New-Item -ItemType Directory -Force -Path $parent | Out-Null
}
$utf8NoBom = [System.Text.UTF8Encoding]::new($false)
[System.IO.File]::WriteAllText($OutputPath, $text, $utf8NoBom)

Write-Output "username sanitized : $env:USERNAME -> %USERPROFILE%"
Write-Output "total replacements : $total"
Write-Output "entries            : $entryCount"
Write-Output "wrote              : $OutputPath"
