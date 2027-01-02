param(
    [string]$Image = 'masterdeploy:phase-e-local',
    [ValidateRange(0, 30)][int]$BuildHoldSeconds = 0,
    [switch]$HeavyBuild
)
$ErrorActionPreference = 'Stop'
function Invoke-Docker {
    $result = & docker @args
    if ($LASTEXITCODE) { throw "Docker command failed: $($args[0])" }
    $result
}
$suffix = [guid]::NewGuid().ToString('N').Substring(0, 12)
$controller = "md-e-ctl-$suffix"
$appName = "md-e-app-$suffix"
$relay = $null
$token = [guid]::NewGuid().ToString('N')
$listener = [System.Net.Sockets.TcpListener]::new([ipaddress]::Loopback, 0)
$listener.Start()
$appPort = $listener.LocalEndpoint.Port
$listener.Stop()
try {
    Invoke-Docker run -d --name $controller -p 127.0.0.1::3000 -v /var/run/docker.sock:/var/run/docker.sock -e "MASTERDEPLOY_BOOTSTRAP_TOKEN=$token" $Image | Out-Null
    # The controller sees only its own loopback. Forward the disposable host port
    # inside its network namespace on Desktop, without exposing another port.
    if ((Invoke-Docker info --format '{{.OperatingSystem}}') -match 'Docker Desktop') {
    $relayScript = @'
import socket, socketserver, threading, sys
port=int(sys.argv[1])
def copy(a,b):
    try:
        while data:=a.recv(16384):
            b.sendall(data)
    except OSError: pass
    try: b.shutdown(socket.SHUT_WR)
    except OSError: pass
class Relay(socketserver.BaseRequestHandler):
    def handle(self):
        with socket.create_connection(('host.docker.internal',port),timeout=4) as peer:
            t=threading.Thread(target=copy,args=(self.request,peer),daemon=True)
            t.start()
            copy(peer,self.request)
socketserver.ThreadingTCPServer(('127.0.0.1',port), Relay).serve_forever()
'@
        $relay = Invoke-Docker run --rm -d --network "container:$controller" python:3.12-slim python -c $relayScript $appPort
    }
    $binding = Invoke-Docker port $controller 3000/tcp
    $api = "http://$binding/api"
    for ($attempt = 0; $attempt -lt 30; $attempt++) {
        try { Invoke-RestMethod "$api/auth/status" -TimeoutSec 2 | Out-Null; break }
        catch { if ($attempt -eq 29) { throw }; Start-Sleep -Milliseconds 300 }
    }
    $headers = @{ 'X-MD-CSRF' = '1' }
    $setup = @{ username = 'release-admin'; password = ([guid]::NewGuid().ToString('N') + 'Aa1!'); bootstrap_token = $token }
    Invoke-RestMethod "$api/auth/setup" -Method Post -ContentType application/json -Headers $headers -SessionVariable trialSession -Body ($setup | ConvertTo-Json) | Out-Null

    $gitSetup = 'git init -q -b main /tmp/work && cd /tmp/work && git config user.email fixture@example.invalid && git config user.name fixture && git init -q --bare /tmp/fixture.git && git remote add origin /tmp/fixture.git && git daemon --detach --export-all --reuseaddr --listen=127.0.0.1 --base-path=/tmp /tmp'
    Invoke-Docker exec $controller sh -ec $gitSetup
    function Set-Fixture([string]$body) {
        $file = Join-Path ([IO.Path]::GetTempPath()) "$suffix.Dockerfile"
        try {
            [IO.File]::WriteAllText($file, $body.Replace("`r`n", "`n") + "`n")
            Invoke-Docker cp $file "${controller}:/tmp/work/Dockerfile"
            Invoke-Docker exec $controller sh -ec 'cd /tmp/work && git add Dockerfile && git commit -qm fixture && git push -q origin main && git ls-remote git://127.0.0.1/fixture.git refs/heads/main'
        } finally { if (Test-Path -LiteralPath $file) { Remove-Item -LiteralPath $file } }
    }
    $measure = $BuildHoldSeconds -or $HeavyBuild
    $workload = Get-Content -LiteralPath (Join-Path $PSScriptRoot 'fixtures/phase_e_workload.Dockerfile') -Raw
    $workload = $workload.Replace('ARG HEAVY_BUILD=1', "ARG HEAVY_BUILD=$([int][bool]$HeavyBuild)")
    $workload = $workload.Replace('ARG BUILD_HOLD_SECONDS=0', "ARG BUILD_HOLD_SECONDS=$BuildHoldSeconds")
    $workload = $workload.Replace('ARG ACCEPTANCE_RUN=shared-fixture', "ARG ACCEPTANCE_RUN=$suffix")
    Set-Fixture $workload
    $body = @{name=$appName; repo_url='git://127.0.0.1/fixture.git'; branch='main'; port=$appPort; server_id='local-server-id'; deploy_type='git'; build_pack_type='dockerfile'}
    $created = Invoke-RestMethod "$api/applications" -WebSession $trialSession -Headers $headers -Method Post -ContentType application/json -Body ($body | ConvertTo-Json)
    function Measure-TrialSample {
        $timer = [Diagnostics.Stopwatch]::StartNew()
        Invoke-RestMethod "$api/auth/status" -WebSession $trialSession -TimeoutSec 5 | Out-Null
        $timer.Stop()
        $stats = Invoke-Docker stats --no-stream --format '{{json .}}' $controller | ConvertFrom-Json
        $builders = @()
        if ($HeavyBuild) {
            $builders = @(Invoke-Docker ps --filter "label=masterdeploy.acceptance.run=$suffix" --format '{{.ID}}' |
                ForEach-Object { & docker stats --no-stream --format '{{json .}}' $_ 2>$null } |
                Where-Object { $_ } | ConvertFrom-Json |
                Select-Object CPUPerc, MemUsage, BlockIO)
        }
        [pscustomobject]@{ api_ms = $timer.Elapsed.TotalMilliseconds; cpu = $stats.CPUPerc; memory = $stats.MemUsage; builders = $builders }
    }
    $samples = [Collections.Generic.List[object]]::new()
    if ($measure) {
        1..8 | ForEach-Object { $samples.Add(@{ phase='idle'; sample=(Measure-TrialSample) }) }
        $diskBefore = Invoke-Docker inspect --size --format '{{.SizeRw}}' $controller
    }
    function Deploy-Fixture([string]$phase) {
        $start = Invoke-RestMethod "$api/deploy/$($created.id)?no_cache=true" -WebSession $trialSession -Headers $headers -Method Post
        for ($attempt = 0; $attempt -lt 180; $attempt++) {
            $detail = Invoke-RestMethod "$api/deployments/single/$($start.id)/logs?limit=65536" -WebSession $trialSession
            if ($detail.is_finished) { return $detail }
            if ($measure -and $detail.chunk -match '\[3/5\]' -and $detail.chunk -notmatch '\[SUCCESS\] Docker image') {
                $samples.Add(@{ phase=$phase; sample=(Measure-TrialSample) })
            }
            Start-Sleep -Milliseconds 500
        }
        throw "Deploy timed out. Latest status: $($detail.status)"
    }
    $first = Deploy-Fixture 'build'
    if ($first.status -ne 'success') { throw "Initial deployment failed: $($first.chunk)" }
    $applicationUrl = "http://127.0.0.1:$appPort/"
    $firstBody = Invoke-RestMethod $applicationUrl -TimeoutSec 5
    if ($firstBody.Trim() -ne 'release-fixture') { throw 'Unexpected application response' }
    if ($measure) {
        $appImageBytes = [long](Invoke-Docker image inspect --format '{{.Size}}' "${appName}:latest")
    }
    $original = Invoke-Docker inspect --format '{{.Id}} {{.State.StartedAt}} {{.Image}}' $appName
    Set-Fixture @"
FROM alpine:3.18
CMD ["sh","-c","exit 42"]
"@
    $second = Deploy-Fixture 'failed-build'
    $current = Invoke-Docker inspect --format '{{.Id}} {{.State.StartedAt}} {{.Image}}' $appName
    # Candidate rejection may preserve V1 without needing a rollback.
    $preserved = $original -ceq $current -and $second.chunk -match 'V1 toxunulmaz'
    if ($second.status -ne 'failed' -or (!$preserved -and $second.chunk -notmatch '\[ROLLBACK SUCCESS\]')) { throw "Rollback unconfirmed: $($second.chunk)" }
    if ((Invoke-RestMethod $applicationUrl -TimeoutSec 5) -ne $firstBody) { throw 'Rollback failed to restore the first response' }
    'PASS: Git clone, Docker build, serving application, failed deploy and continuity of the first version'
    if ($measure) {
        if (!($samples | Where-Object phase -eq 'build')) { throw 'No build-phase samples collected' }
        [ordered]@{
            image_id = (Invoke-Docker image inspect --format '{{.Id}}' $Image)
            build_hold_seconds = $BuildHoldSeconds
            heavy_build = [bool]$HeavyBuild
            application_image_bytes = $appImageBytes
            controller_writable_bytes_before = [long]$diskBefore
            controller_writable_bytes_after = [long](Invoke-Docker inspect --size --format '{{.SizeRw}}' $controller)
            samples = $samples
        } | ConvertTo-Json -Depth 5
    }
} finally {
    if ($relay) { docker rm -f $relay | Out-Null }
    docker rm -fv $appName $controller 2>$null | Out-Null
    docker image rm "${appName}:latest" 2>$null | Out-Null
}
