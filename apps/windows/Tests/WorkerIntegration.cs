using System.Buffers.Binary;
using System.IO;
using System.Net;
using System.Net.Sockets;
using System.Security.Cryptography;
using System.Text;
using System.Text.Json;
using System.Windows.Automation;
using System.Windows.Controls;
using Qiao;

internal static partial class Program
{
    static void CheckWorkerPanel(Desktop window)
    {
        window.Page="设置";
        window.Category="算力节点";
        window.Render();
        bool HasButton(string name)
        {
            window.UpdateLayout();
            return Find<Button>(window).Any(b=>AutomationProperties.GetName(b)==name);
        }
        var ready=new WorkerStandbyEvent("ready",DirectAssistCode:"QIAO-D1-example",AssistCode:"482-917-305",Passcode:"K7M4P9");
        window.HandleWorkerEvent(ready);
        window.HandleWorkerEvent(Backend.ParseWorkerEvent("""{"event":"error","message":"temporary warning"}""")!);
        Check(HasButton("复制完整协助码"),"unrelated errors preserve the active relay code");
        window.HandleWorkerEvent(Backend.ParseWorkerEvent("""{"event":"error","relay_unavailable":true}""")!);
        Check(!HasButton("复制完整协助码") && HasButton("复制直连协助码") &&
            !Find<TextBlock>(window).Any(t=>t.Text.Contains("K7M4P9")),"expired relay code removed, direct fallback offered");
        window.HandleWorkerEvent(ready);
        Check(!HasButton("复制完整协助码"),"late ready cannot restore an invalidated code");
        window.HandleWorkerEvent(new WorkerStandbyEvent("paired",Mode:"direct"));
        Check(!HasButton("复制直连协助码") && HasButton("重新配对"),"paired UI clears all pairing codes");
        window.HandleWorkerEvent(new WorkerStandbyEvent("connected",Online:true));
        window.HandleWorkerEvent(Backend.ParseWorkerEvent("""{"event":"jobs","active":1}""")!);
        window.UpdateLayout();
        Check(Find<TextBlock>(window).Any(t=>t.Text.StartsWith("正在执行 1 项任务")),"running job shown in worker settings");
        window.HandleWorkerEvent(Backend.ParseWorkerEvent("""{"event":"jobs","active":0,"finished_ok":true}""")!);
        window.UpdateLayout();
        Check(Find<TextBlock>(window).Any(t=>t.Text.StartsWith("已连接，等待任务")),"worker returns to idle");
    }

    // Stand in for the Unix Hub on loopback only. No credentials from the operator,
    // LAN advertisements, remote services or model invocations. Only run Git's version check.
    static async Task CheckWorker(Backend backend, string temp, CancellationToken token)
    {
        using var deadline=CancellationTokenSource.CreateLinkedTokenSource(token);
        deadline.CancelAfter(TimeSpan.FromSeconds(15));
        var ct=deadline.Token;
        string dir=Path.Combine(temp,"isolated worker");
        using var hub=new TcpListener(IPAddress.Loopback,0);
        hub.Start();
        var address=hub.LocalEndpoint.ToString();
        var ready=new TaskCompletionSource<WorkerStandbyEvent>(TaskCreationOptions.RunContinuationsAsynchronously);
        var online=new TaskCompletionSource<WorkerStandbyEvent>(TaskCreationOptions.RunContinuationsAsynchronously);
        var finished=new TaskCompletionSource<WorkerStandbyEvent>(TaskCreationOptions.RunContinuationsAsynchronously);
        int offers=0;
        string sas="";
        bool paired=false,confirmed=false,working=false;
        var process=backend.RunWorkerUp("测试节点",null,false,e=>{
            if(e.Kind=="ready") ready.TrySetResult(e);
            if(e.Kind=="paired") paired=true;
            if(e.Kind=="connected"&&e.Online) online.TrySetResult(e);
            if(e.Kind=="jobs" && e.ActiveJobs==1) working=true;
            if(e.Kind=="jobs" && e.ActiveJobs==0) finished.TrySetResult(e);
            if(e.Kind=="error") throw new Exception(e.Message);
        },(id,mode,name,addr,code)=>{
            bool valid=id.StartsWith("off_")&&mode=="lan"&&code==sas&&name=="本机测试"&&addr==address;
            confirmed=valid && ++offers==2;
            return Task.FromResult<(bool,string?)>((confirmed,null));
        },ct,dir);

        static string Hex(byte[] bytes)=>Convert.ToHexString(bytes).ToLowerInvariant();
        var secret=Hex(RandomNumberGenerator.GetBytes(32));
        var pin="sha256:"+Hex(RandomNumberGenerator.GetBytes(32));
        var invite="qenroll_"+Hex(RandomNumberGenerator.GetBytes(32));
        var bearer="qnode_"+Hex(RandomNumberGenerator.GetBytes(32));
        var jobId="job-"+Hex(RandomNumberGenerator.GetBytes(16));
        var claim="qclaim_"+Hex(RandomNumberGenerator.GetBytes(32));

        async Task<JsonElement> Request(int port,object message)
        {
            using var client=new TcpClient();
            await client.ConnectAsync(IPAddress.Loopback,port,ct);
            var net=client.GetStream();
            await net.WriteAsync(Encoding.UTF8.GetBytes(JsonSerializer.Serialize(message)+"\n"),ct);
            using var reader=new StreamReader(net);
            var json=await reader.ReadLineAsync(ct);
            return JsonSerializer.Deserialize<JsonElement>(json ?? throw new EndOfStreamException());
        }

        async Task ServeHub()
        {
            var complete=$"/v1/jobs/{jobId}/complete";
            var stopped=$"/v1/jobs/{jobId}/stopped";
            string[] paths=["/v1/pair","/v1/nodes/heartbeat","/v1/jobs/poll",complete,stopped];
            foreach(var expected in paths)
            {
                using var client=await hub.AcceptTcpClientAsync(ct);
                var stream=client.GetStream();
                byte[] challenge=new byte[128];
                await stream.ReadExactlyAsync(challenge,ct);
                var nonce=Encoding.ASCII.GetString(challenge,64,64);
                var binding=$"{client.Client.RemoteEndPoint} {client.Client.LocalEndPoint}";
                var response=HMACSHA256.HashData(Encoding.ASCII.GetBytes(secret),
                    Encoding.ASCII.GetBytes($"qiao loopback server v1 {nonce} {pin} {binding}"));
                await stream.WriteAsync(Encoding.ASCII.GetBytes(Hex(response)),ct);
                using var reader=new StreamReader(stream,Encoding.Latin1,false);
                var path=(await reader.ReadLineAsync(ct))?.Split(' ')[1];
                int length=0;
                while(await reader.ReadLineAsync(ct) is {Length:>0} line)
                    if(line.StartsWith("Content-Length:",StringComparison.OrdinalIgnoreCase))
                        length=int.Parse(line.Split(':')[1]);
                var body=new char[length];
                if(await reader.ReadBlockAsync(body.AsMemory(),ct)!=length) throw new EndOfStreamException();
                var payload=Encoding.Latin1.GetBytes(body);
                var data=JsonSerializer.Deserialize<JsonElement>(payload);
                Check(path==expected,"local Hub request "+path);
                object reply=path switch {
                    "/v1/pair"=>new {node_id="test-node",bearer,pin,local_key=secret},
                    "/v1/nodes/heartbeat"=>new {node_id="test-node",hb_seq=data.GetProperty("hb_seq").GetInt64(),ttl_remaining_ms=30000},
                    "/v1/jobs/poll"=>new {job=new {
                        job_id=jobId,reservation_id="r1",claim_token=claim,run_uuid=Guid.NewGuid(),task_id=1,
                        attempt=1,lease_ttl_ms=30000,spec=new {
                            kind="check_only",agent="check",prompt="",idle_timeout_secs=5,wall_timeout_secs=10,
                            check_command=new[] {backend.Tools["git"],"--version"}
                        }}},
                    _=>new {ok=true}
                };
                if(path==complete)
                {
                    var result=data.GetProperty("result");
                    Check(data.GetProperty("claim_token").GetString()==claim && result.GetProperty("ok").GetBoolean() &&
                        result.GetProperty("check_log").GetString()!.Contains("git version"),"job result includes Git version");
                }
                if(path==stopped)
                    Check(data.GetProperty("claim_token").GetString()==claim && data.TryGetProperty("cleanup_status",out _),
                        "worker reports process cleanup");
                var json=JsonSerializer.Serialize(reply);
                var packet="HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nConnection: close\r\nContent-Length: "+Encoding.UTF8.GetByteCount(json)+"\r\n\r\n"+json;
                await stream.WriteAsync(Encoding.UTF8.GetBytes(packet),ct);
            }
        }

        async Task Verify()
        {
            var row=await ready.Task.WaitAsync(ct);
            Check(row is {LanIp:"127.0.0.1",LanDiscovery:false,OfferPort:>0,Name:"测试节点",AlreadyPaired:false} &&
                row.DirectAssistCode.StartsWith("QIAO-D1-") && row.AssistCode is null,"worker up: local standby, direct code, Unicode name");
            var hello=await Request(row.OfferPort,new {op="hello"});
            var nonce=hello.GetProperty("beacon").GetProperty("nonce").GetString();
            var digest=SHA256.HashData(Encoding.UTF8.GetBytes($"qiao-sas-v1\0{pin}\0{nonce}\0{invite}"));
            var value=BinaryPrimitives.ReadUInt32BigEndian(digest)%1000000;
            sas=$"{value/1000:D3} {value%1000:D3}";
            var offer=new {op="lan_offer",offer=new {
                version="qiao-lan-v1",hub_name="本机测试",hub_addr=address,hub_pin=pin,local_key=secret,
                enroll_token=invite,sas_code=sas,expires_at_ms=DateTimeOffset.UtcNow.AddMinutes(1).ToUnixTimeMilliseconds()}};
            var refusal=await Request(row.OfferPort,offer);
            Check(offers==1&&!refusal.GetProperty("reply").GetProperty("accepted").GetBoolean()
                &&!File.Exists(Path.Combine(dir,"worker.json")),"offer declined through stdin without pairing");
            var server=ServeHub();
            var accepted=await Request(row.OfferPort,offer);
            if(!accepted.GetProperty("reply").GetProperty("accepted").GetBoolean())
                throw new InvalidOperationException(accepted.GetProperty("reply").GetProperty("reason").GetString());
            await server;
            var hb=await online.Task.WaitAsync(ct);
            Check(confirmed&&paired&&hb is {NodeId:"test-node",Online:true,Relayed:false}&&File.Exists(Path.Combine(dir,"worker.json")),
                "consent, pairing, private state and first heartbeat");
            Check((await finished.Task.WaitAsync(ct)).FinishedOk==true && working,"worker reports active and completed jobs");
        }

        try { await await Task.WhenAny(process,Verify()); }
        finally
        {
            deadline.Cancel();
            try {await process;} catch(OperationCanceledException) {}
        }
    }
}
