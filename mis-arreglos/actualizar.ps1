# Trae la última versión oficial de PixelPerch, le pone encima los arreglos de
# esta rama, corre las pruebas, compila e instala. Si algo falla, no instala.
#   -Probar      hace todo menos instalar
#   -Reinstalar  instala aunque no haya versión nueva
param(
    [switch]$Probar,
    [switch]$Reinstalar,
    [string]$App = (Join-Path "$env:ProgramFiles" 'PixelPerch')
)
$ErrorActionPreference = 'Stop'
$raiz = Split-Path $PSScriptRoot -Parent
$oficial = 'https://github.com/Rover1218/PixelPerch'
$prueba = Join-Path $raiz '.tmp/prueba'
$datos = Join-Path $App 'data'
$autor = '-c', 'user.name=yosoymitxel', '-c', 'user.email=44605381+yosoymitxel@users.noreply.github.com'

function Correr($programa) {
    & $programa @args
    if ($LASTEXITCODE) { throw "Falló: $programa $args" }
}
function Quitar-Prueba {
    if (Test-Path $prueba) { git worktree remove --force $prueba }
    git worktree prune
}
# Pide el permiso de Windows; PixelPerch se cierra y se abre solo.
function Instalar($exe) {
    $p = Start-Process $exe -ArgumentList '--update', "`"$App`"" -Verb RunAs -PassThru
    if (-not $p.WaitForExit(120000)) { throw 'El instalador no terminó en dos minutos.' }
    if ($p.ExitCode) { throw "El instalador falló ($($p.ExitCode))." }
}
function Abierto { [bool](Get-Process pixelperch -ErrorAction SilentlyContinue | Where-Object Path -eq (Join-Path $App 'pixelperch.exe')) }
# Arrancó, y sigue abierto unos segundos después.
function Anda {
    foreach ($i in 1..30) {
        if (Abierto) { Start-Sleep 5; return (Abierto) }
        Start-Sleep 1
    }
    $false
}

Push-Location $raiz
try {
    if (git status --porcelain --untracked-files=no) { throw 'Hay cambios sin guardar en esta carpeta.' }
    if ((git branch --show-current) -ne 'mis-arreglos') { throw 'Esta carpeta no está en la rama mis-arreglos.' }

    if ((git remote) -notcontains 'oficial') { Correr git remote add oficial $oficial }
    Correr git fetch --quiet --tags oficial main
    $nueva = git tag --list 'v*' | Where-Object { $_ -match '^v\d+\.\d+\.\d+$' } | Sort-Object { [version]$_.Substring(1) } | Select-Object -Last 1
    if (-not $nueva) { throw 'No encontré versiones oficiales.' }
    git merge-base --is-ancestor $nueva HEAD
    $alDia = $LASTEXITCODE -eq 0
    if ($alDia -and -not ($Probar -or $Reinstalar)) { "Ya tenés la última versión ($nueva) con tus arreglos."; return }

    # Sin versión nueva, el ensayo va contra lo último que publicó el proyecto.
    $destino = if (-not $alDia) { $nueva } elseif ($Probar) { 'oficial/main' } else { 'HEAD' }
    "Preparando $destino con tus arreglos..."
    Quitar-Prueba
    Correr git worktree add --quiet --detach $prueba $destino
    foreach ($c in git rev-list --reverse --no-merges --right-only --cherry-pick "$destino...HEAD") {
        $titulo = git log -1 --format=%s $c
        git -C $prueba @autor cherry-pick $c | Out-Null
        if ($LASTEXITCODE) {
            if (git -C $prueba status --porcelain) { throw "Choca con la versión nueva: $titulo. No se instaló nada." }
            Correr git -C $prueba cherry-pick --skip
            "Ya viene en la oficial: $titulo"
        } else { "Aplicado: $titulo" }
    }

    $env:CARGO_TARGET_DIR = Join-Path $raiz 'target'
    # Rust puede no estar en el PATH, y el predeterminado puede no ser el de MSVC.
    $env:Path += ";$env:USERPROFILE\.cargo\bin"
    $env:RUSTUP_TOOLCHAIN = 'stable-x86_64-pc-windows-msvc'
    Push-Location $prueba
    try { Correr cargo test --quiet; Correr cargo build --release } finally { Pop-Location }
    if ($Probar) { 'Ensayo bien: se puede aplicar, pasa las pruebas y compila. No se instaló nada.'; return }

    $copia = Join-Path (Split-Path $raiz -Parent) "PixelPerch-copias/$(Get-Date -Format yyyy-MM-dd-HHmm)"
    New-Item -ItemType Directory $copia | Out-Null
    Copy-Item (Join-Path $App 'pixelperch.exe'), $datos $copia -Recurse
    $config = (Get-FileHash (Join-Path $datos 'config.toml')).Hash
    if ((Get-FileHash (Join-Path $copia 'data/config.toml')).Hash -ne $config) { throw 'La copia no quedó igual. No se instaló nada.' }
    "Copia: $copia"

    'Aceptá el permiso de Windows.'
    Instalar (Join-Path $env:CARGO_TARGET_DIR 'release/pixelperch.exe')
    if (-not (Anda)) {
        'No arrancó; vuelvo a la anterior. Aceptá el permiso otra vez.'
        Instalar (Join-Path $copia 'pixelperch.exe')
        throw 'La versión nueva no arrancó y volví a poner la anterior.'
    }
    Correr git reset --quiet --hard (git -C $prueba rev-parse HEAD)

    "Listo: PixelPerch $nueva con tus arreglos."
    if ((Get-FileHash (Join-Path $datos 'config.toml')).Hash -ne $config) { "Ojo: la configuración cambió. La anterior está en $copia." }
    try {
        $f = Join-Path $datos 'permiso.tmp'
        Set-Content $f 1; Remove-Item $f
    } catch {
        'Ojo: PixelPerch no puede guardar en su carpeta. En una terminal como administrador:'
        "icacls `"$datos`" /grant `"${env:USERNAME}:(OI)(CI)M`""
    }
} finally {
    Quitar-Prueba
    Pop-Location
}
