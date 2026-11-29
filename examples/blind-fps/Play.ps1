param(
    [ValidateSet("station", "warehouse", "station-1v1", "warehouse-1v1")][string]$Map,
    [string]$Server = "127.0.0.1",
    [string]$RoomCode
)

$ErrorActionPreference = "Stop"
$game = Join-Path $PSScriptRoot "Game.exe"
if (-not (Test-Path -LiteralPath $game -PathType Leaf)) {
    $game = Join-Path $PSScriptRoot "../../target/debug/futty-editor.exe"
}

if (-not $Map) {
    if ($PSBoundParameters.ContainsKey("Server")) { $env:FUTTY_BLIND_SERVER = $Server }
    if ($RoomCode) { $env:FUTTY_ROOM_CODE = $RoomCode }
    & $game --blind-fps $PSScriptRoot
    exit $LASTEXITCODE
}

try {
    if (-not (Test-Path -LiteralPath $game -PathType Leaf)) {
        throw "Game.exe was not found. Extract the entire Blind FPS client package first."
    }
    $port = @{ station = 37930; warehouse = 37931; 'station-1v1' = 37932; 'warehouse-1v1' = 37933 }[$Map]
    if ($Server -ne "127.0.0.1") {
        if (-not $RoomCode) { $RoomCode = $env:FUTTY_ROOM_CODE }
        if (-not $RoomCode) { $RoomCode = Read-Host "Paste or type the room code, then press Enter" }
        $roomId = [Guid]::Empty
        if (-not [Guid]::TryParse($RoomCode, [ref]$roomId)) {
            throw "The room code must be the UUID supplied by the server."
        }
        $env:FUTTY_ROOM_CODE = $roomId.ToString()
    }
    $scene = Join-Path $PSScriptRoot "$Map.futty.scene.ron"
    & $game --join $scene "${Server}:${port}"
} catch {
    Write-Host $_.Exception.Message
    exit 1
}
