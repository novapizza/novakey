# Install the language data built in mixed/data for the Japanese pairs, where
# NovaKey looks for it. For development only: while this copy is there, NovaKey
# does not download the packs. Delete the `local` folders to get them again.
param([string]$AppData = $env:APPDATA)
$ErrorActionPreference = "Stop"
$data = Join-Path $PSScriptRoot "..\..\mixed\data"
$packs = @{
    "ja"       = "jpk.dict", "jpk.lm", "jpk.enlm"
    "vi-mixed" = "vi\syllables.tsv", "vi\marked.tsv", "vi\vi.lm"
}
foreach ($name in $packs.Keys) {
    foreach ($file in $packs[$name]) {
        $to = Join-Path $AppData "NovaKey\packs\$name\local\$file"
        [void](New-Item -ItemType Directory -Force (Split-Path $to))
        Copy-Item (Join-Path $data $file) $to
    }
}
"Installed in $(Join-Path $AppData 'NovaKey\packs')"
