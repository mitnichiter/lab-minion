#Requires -Version 7.0
[CmdletBinding(SupportsShouldProcess = $true)]
param(
    [string]$BinaryDirectory = (Join-Path (Split-Path -Parent $PSScriptRoot) 'target\x86_64-pc-windows-msvc\release')
)

Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'
if (-not $IsWindows -or -not [Environment]::Is64BitProcess) {
    throw 'This harness requires 64-bit PowerShell 7 on Windows 10/11 x64.'
}
$root = Split-Path -Parent $PSScriptRoot
$BinaryDirectory = [IO.Path]::GetFullPath($BinaryDirectory)
$agent = Join-Path $BinaryDirectory 'minion-agent.exe'
$desktop = Join-Path $BinaryDirectory 'minion-desktop.exe'
foreach ($path in @($agent, $desktop)) {
    if (-not (Test-Path -LiteralPath $path -PathType Leaf)) { throw "Build the matching release binaries first: $path" }
}
if (-not $PSCmdlet.ShouldProcess($root, 'Run finite real-metrics/TLS checks; capture a desktop JPEG; show timed nonblocking previews; make no service, task, firewall, browser-policy, or input-lock changes')) {
    return
}

if (-not ('LabMinionSmoke.Pinning' -as [type])) {
    Add-Type -TypeDefinition @'
using System;
using System.IO;
using System.Linq;
using System.Net.Http;
using System.Net.Security;
using System.Net.WebSockets;
using System.Security.Cryptography.X509Certificates;
using System.Text;
using System.Threading;
using System.Threading.Tasks;
namespace LabMinionSmoke {
    public static class Pinning {
        private static bool Matches(byte[] expected, X509Certificate actual, SslPolicyErrors errors) {
            if (actual == null || (errors & ~SslPolicyErrors.RemoteCertificateChainErrors) != SslPolicyErrors.None) return false;
            return expected.SequenceEqual(actual.GetRawCertData());
        }
        public static HttpClient Http(byte[] expected) {
            var handler = new HttpClientHandler();
            handler.UseProxy = false;
            handler.AllowAutoRedirect = false;
            handler.ServerCertificateCustomValidationCallback = (request, cert, chain, errors) => Matches(expected, cert, errors);
            return new HttpClient(handler) { Timeout = TimeSpan.FromSeconds(2) };
        }
        public static ClientWebSocket Socket(byte[] expected) {
            var socket = new ClientWebSocket();
            socket.Options.Proxy = null;
            socket.Options.RemoteCertificateValidationCallback = (sender, cert, chain, errors) => Matches(expected, cert, errors);
            return socket;
        }
        public static async Task<string> TextFrame(ClientWebSocket socket) {
            using (var timeout = new CancellationTokenSource(TimeSpan.FromSeconds(5)))
            using (var body = new MemoryStream()) {
                var buffer = new byte[8192];
                WebSocketReceiveResult part;
                do {
                    part = await socket.ReceiveAsync(new ArraySegment<byte>(buffer), timeout.Token);
                    if (part.MessageType != WebSocketMessageType.Text) throw new InvalidDataException("Expected a JSON telemetry text message.");
                    if (body.Length + part.Count > 131072) throw new InvalidDataException("Telemetry message exceeds smoke-check limit.");
                    body.Write(buffer, 0, part.Count);
                } while (!part.EndOfMessage);
                return Encoding.UTF8.GetString(body.ToArray());
            }
        }
        public static async Task AssertCloseWithin(ClientWebSocket socket, int seconds) {
            using (var timeout = new CancellationTokenSource(TimeSpan.FromSeconds(seconds))) {
                var buffer = new byte[8192];
                var messageBytes = 0;
                try {
                    while (true) {
                        var part = await socket.ReceiveAsync(new ArraySegment<byte>(buffer), timeout.Token);
                        if (part.MessageType == WebSocketMessageType.Close) return;
                        if (part.MessageType != WebSocketMessageType.Text) throw new InvalidDataException("Unexpected binary message while waiting for grant expiry.");
                        messageBytes += part.Count;
                        if (messageBytes > 131072) throw new InvalidDataException("Telemetry message exceeds smoke-check limit.");
                        if (part.EndOfMessage) messageBytes = 0;
                    }
                } catch (OperationCanceledException error) {
                    throw new TimeoutException("Server did not close the expired telemetry WebSocket within the deadline.", error);
                }
            }
        }
    }
}
'@
}

function Invoke-SmokeNative {
    param([string]$Executable, [string[]]$Arguments)
    & $Executable @Arguments
    if ($LASTEXITCODE -ne 0) { throw "Native smoke step failed: $([IO.Path]::GetFileName($Executable)); exit $LASTEXITCODE" }
}
function New-SmokeGrant {
    param([string]$Scope, [ValidateRange(1, 3600)][int]$TtlSecs = 120)
    $token = (& $agent grant --config $config --actor 'local-smoke' --scope $Scope --ttl $TtlSecs | Out-String).Trim()
    if ($LASTEXITCODE -ne 0 -or $token -notmatch '^[A-Za-z0-9_-]+\.[A-Za-z0-9_-]+\.[A-Za-z0-9_-]+$') {
        throw 'Could not obtain a valid-shaped local smoke grant.'
    }
    return $token
}
function Invoke-SmokeGet {
    param([string]$Route, [string]$Token)
    $request = [Net.Http.HttpRequestMessage]::new([Net.Http.HttpMethod]::Get, $Route)
    try {
        if ($Token) { $request.Headers.Authorization = [Net.Http.Headers.AuthenticationHeaderValue]::new('Bearer', $Token) }
        $response = $client.SendAsync($request).GetAwaiter().GetResult()
        try {
            return [pscustomobject]@{ Status = [int]$response.StatusCode; Body = $response.Content.ReadAsStringAsync().GetAwaiter().GetResult() }
        } finally { $response.Dispose() }
    } finally { $request.Dispose() }
}

$artifactDirectory = Join-Path $root ('.artifacts\smoke-' + [Guid]::NewGuid().ToString('N'))
$dataDirectory = Join-Path $artifactDirectory 'private-state'
$config = Join-Path $dataDirectory 'config.toml'
$server = $null
$client = $null
$socket = $null
$connectTimeout = $null
$readGrant = $null
$wrongScopeGrant = $null
$expiryGrant = $null
$null = New-Item -ItemType Directory -Path $artifactDirectory -Force
try {
    $listener = [Net.Sockets.TcpListener]::new([Net.IPAddress]::Loopback, 0)
    try {
        $listener.Start()
        $port = $listener.LocalEndpoint.Port
    } finally { $listener.Stop() }
    Invoke-SmokeNative $agent @('init', '--data-dir', $dataDirectory, '--name', 'Local smoke PC', '--bind', "127.0.0.1:$port", '--local-only')
    $samples = @(& $agent sample --count 2 --interval-ms 250)
    if ($LASTEXITCODE -ne 0 -or $samples.Count -ne 2) { throw 'Finite sample command did not return two JSONL samples.' }
    foreach ($line in $samples) {
        $sample = $line | ConvertFrom-Json
        if ($sample.schema_version -ne 1 -or $sample.memory_total_bytes -le 0) { throw 'Sample lacks real schema-v1 memory telemetry.' }
    }
    [IO.File]::WriteAllLines((Join-Path $artifactDirectory 'samples.jsonl'), [string[]]$samples)

    $pem = [IO.File]::ReadAllText((Join-Path $dataDirectory 'tls-cert.pem'))
    $der = [Convert]::FromBase64String(($pem -replace '-----BEGIN CERTIFICATE-----|-----END CERTIFICATE-----|\s', ''))
    $client = [LabMinionSmoke.Pinning]::Http($der)
    $client.BaseAddress = [uri]"https://localhost:$port/"
    $server = Start-Process -FilePath $agent -ArgumentList @('run', '--config', ('"' + $config + '"')) -PassThru -WindowStyle Hidden -RedirectStandardOutput (Join-Path $artifactDirectory 'agent.stdout.log') -RedirectStandardError (Join-Path $artifactDirectory 'agent.stderr.log')
    $startup = [Diagnostics.Stopwatch]::StartNew()
    $ready = $false
    while ($startup.Elapsed.TotalSeconds -lt 10) {
        if ($server.HasExited) { throw 'Console agent exited during startup; inspect the artifact logs.' }
        try {
            $health = Invoke-SmokeGet 'health'
            if ($health.Status -eq 200 -and ($health.Body | ConvertFrom-Json).status -eq 'local_only') { $ready = $true; break }
        } catch [Net.Http.HttpRequestException] {
            # Only connection startup failures are retried; assertion failures are not swallowed.
        } catch [Threading.Tasks.TaskCanceledException] {
            # Bound readiness waits to the startup deadline.
        }
        Start-Sleep -Milliseconds 150
    }
    if (-not $ready) { throw 'TLS agent did not become ready within the startup deadline.' }
    [IO.File]::WriteAllText((Join-Path $artifactDirectory 'health.json'), $health.Body)
    $unauthorized = Invoke-SmokeGet 'v1/telemetry'
    if ($unauthorized.Status -ne 401) { throw "Unauthenticated telemetry returned $($unauthorized.Status), expected 401." }
    $readGrant = New-SmokeGrant 'telemetry:read'
    $authorized = Invoke-SmokeGet 'v1/telemetry' $readGrant
    if ($authorized.Status -ne 200) { throw "Authorized telemetry returned $($authorized.Status), expected 200." }
    $telemetry = $authorized.Body | ConvertFrom-Json
    if ($telemetry.device_id -ne ($health.Body | ConvertFrom-Json).device_id) { throw 'Telemetry and health report different devices.' }
    [IO.File]::WriteAllText((Join-Path $artifactDirectory 'telemetry.json'), $authorized.Body)
    $wrongScopeGrant = New-SmokeGrant 'audit:read'
    $forbidden = Invoke-SmokeGet 'v1/telemetry' $wrongScopeGrant
    if ($forbidden.Status -ne 403) { throw "Valid grant with wrong scope returned $($forbidden.Status), expected 403." }

    $socket = [LabMinionSmoke.Pinning]::Socket($der)
    $socket.Options.SetRequestHeader('Authorization', 'Bearer ' + $readGrant)
    $connectTimeout = [Threading.CancellationTokenSource]::new([TimeSpan]::FromSeconds(5))
    $socket.ConnectAsync([uri]"wss://localhost:$port/v1/telemetry/stream", $connectTimeout.Token).GetAwaiter().GetResult()
    $frame = [LabMinionSmoke.Pinning]::TextFrame($socket).GetAwaiter().GetResult()
    if (($frame | ConvertFrom-Json).device_id -ne $telemetry.device_id) { throw 'Telemetry WebSocket returned the wrong device.' }
    [IO.File]::WriteAllText((Join-Path $artifactDirectory 'telemetry-stream.json'), $frame)
    $socket.Abort()
    $socket.Dispose()
    $socket = $null
    $connectTimeout.Dispose()
    $connectTimeout = $null

    $expiryGrant = New-SmokeGrant 'telemetry:read' -TtlSecs 2
    $socket = [LabMinionSmoke.Pinning]::Socket($der)
    $socket.Options.SetRequestHeader('Authorization', 'Bearer ' + $expiryGrant)
    $connectTimeout = [Threading.CancellationTokenSource]::new([TimeSpan]::FromSeconds(5))
    $socket.ConnectAsync([uri]"wss://localhost:$port/v1/telemetry/stream", $connectTimeout.Token).GetAwaiter().GetResult()
    $expiryFrame = [LabMinionSmoke.Pinning]::TextFrame($socket).GetAwaiter().GetResult()
    if (($expiryFrame | ConvertFrom-Json).device_id -ne $telemetry.device_id) { throw 'Short-lived telemetry WebSocket returned the wrong device.' }
    [LabMinionSmoke.Pinning]::AssertCloseWithin($socket, 5).GetAwaiter().GetResult()
    $socket.Abort()
    $socket.Dispose()
    $socket = $null
    $expiryGrant = $null

    $jpegPath = Join-Path $artifactDirectory 'desktop.jpg'
    Invoke-SmokeNative $desktop @('capture', '--output', $jpegPath, '--max-width', '1280', '--quality', '65')
    $jpeg = [IO.File]::OpenRead($jpegPath)
    try {
        if ($jpeg.Length -le 4 -or $jpeg.ReadByte() -ne 255 -or $jpeg.ReadByte() -ne 216) { throw 'Capture did not produce a JPEG file.' }
    } finally { $jpeg.Dispose() }
    Invoke-SmokeNative $desktop @('preview-notice', '--seconds', '3')
    Invoke-SmokeNative $desktop @('preview-overlay', '--seconds', '3')
    $policyPath = Join-Path $artifactDirectory 'policy.json'
    $policy = @{ policy_id = [Guid]::NewGuid().ToString(); version = 1; blocked_urls = @('example.com'); allowed_urls = @('https://example.com/approved') }
    [IO.File]::WriteAllText($policyPath, ($policy | ConvertTo-Json))
    $plan = (& $desktop policy-plan --file $policyPath | Out-String)
    if ($LASTEXITCODE -ne 0) { throw 'Read-only browser policy plan failed.' }
    $null = $plan | ConvertFrom-Json
    [IO.File]::WriteAllText((Join-Path $artifactDirectory 'policy-plan.json'), $plan)
    Write-Output "Smoke checks completed. Artifacts: $artifactDirectory"
    Write-Output 'No input lock, browser policy application, service installation, logon task, or firewall change was requested. Interactive helper acknowledgment and screen-stream readiness require a separate real-user session check.'
} finally {
    $readGrant = $null
    $wrongScopeGrant = $null
    $expiryGrant = $null
    if ($socket) { $socket.Abort(); $socket.Dispose() }
    if ($connectTimeout) { $connectTimeout.Dispose() }
    if ($client) { $client.Dispose() }
    if ($server) {
        if (-not $server.HasExited) { $server.Kill(); $null = $server.WaitForExit(10000) }
        if (-not $server.HasExited) { throw 'Smoke agent did not exit; its private data was retained for safety.' }
        $server.Dispose()
    }
    if (Test-Path -LiteralPath $dataDirectory) { Remove-Item -LiteralPath $dataDirectory -Recurse -Force }
}
