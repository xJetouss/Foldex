[Console]::OutputEncoding = [System.Text.Encoding]::UTF8
$d = Get-Date -Format "yyyy-MM-dd"
$p = Join-Path $args[0] $d
$i = 2
while (Test-Path -LiteralPath $p) { $p = Join-Path $args[0] "$d ($i)"; $i++ }
New-Item -ItemType Directory -Path $p | Out-Null
"Folder $(Split-Path $p -Leaf) created"
