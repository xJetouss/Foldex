[Console]::OutputEncoding = [System.Text.Encoding]::UTF8
$ziel = if ($args.Count -gt 1 -and $args[1]) { $args[1] } else { $args[0] }
$leer = Get-ChildItem -LiteralPath $ziel -Directory -Recurse -ErrorAction SilentlyContinue | Where-Object { -not (Get-ChildItem -LiteralPath $_.FullName -Force -ErrorAction SilentlyContinue | Select-Object -First 1) }
if (-not $leer) { "No empty folders." } else { $leer | ForEach-Object { $_.FullName.Substring($ziel.Length).TrimStart("\") }; ""; "$(@($leer).Count) empty folder(s)" }
