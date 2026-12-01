//! Remote Linux monitoring and diagnostics migrated from FinalShell's
//! internal/monitor package. Collection is performed through isolated SSH
//! exec channels; scripts are fed on stdin to avoid login-shell assumptions.

use std::{collections::{BTreeMap, HashMap, HashSet}, net::{IpAddr, Ipv4Addr, Ipv6Addr}, time::Duration};

use crate::ssh::{SshClient, SshError};

pub const HISTORY_LEN: usize = 60;
const MARK: &str = "---FINALLYSHELL:";
const STATS_SCRIPT: &str = r#"export LC_ALL=C
m() { echo "---FINALLYSHELL:$1---"; }
m uptime; cat /proc/uptime 2>/dev/null
m load; cat /proc/loadavg 2>/dev/null
m cpu; head -1 /proc/stat 2>/dev/null
m mem; grep -E '^(MemTotal|MemAvailable|SwapTotal|SwapFree):' /proc/meminfo 2>/dev/null
m net; cat /proc/net/dev 2>/dev/null
m disks; df -kP -x tmpfs -x devtmpfs -x overlay -x squashfs 2>/dev/null || df -kP 2>/dev/null
m procs; ps -eo rss=,pcpu=,comm= --sort=-rss 2>/dev/null | head -5
m end
"#;
const SYSINFO_SCRIPT: &str = r#"export LC_ALL=C
m() { echo "---FINALLYSHELL:$1---"; }
m hostname; hostname 2>/dev/null || uname -n
m uname; uname -s; uname -r; uname -m
m os; { cat /etc/os-release || cat /usr/lib/os-release; } 2>/dev/null | grep -E '^(PRETTY_NAME|NAME|VERSION)='
m cpu; grep -E '^(processor|model name|physical id|core id|Hardware|Model|Processor)[[:space:]]*:' /proc/cpuinfo 2>/dev/null
m mem; grep -E '^(MemTotal|SwapTotal):' /proc/meminfo 2>/dev/null
m uptime; cat /proc/uptime 2>/dev/null
m addr; ip -o addr show 2>/dev/null || ifconfig -a 2>/dev/null
m disks; for d in /sys/block/*; do [ -r "$d/size" ] || continue; n=${d##*/}; case "$n" in loop*|ram*|zram*|dm-*|sr*|fd*|nbd*) continue;; esac; echo "$n $(cat "$d/size") $(cat "$d/device/model" 2>/dev/null)"; done
m end
"#;
const PROCESS_SCRIPT: &str = r#"export LC_ALL=C
m() { echo "---FINALLYSHELL:$1---"; }
m uname; uname -s
m ps; ps -eo pid=,ppid=,user=,rss=,pcpu=,stat=,args= 2>/dev/null
m end
"#;
const NETWORK_SCRIPT: &str = r#"export LC_ALL=C
m() { echo "---FINALLYSHELL:$1---"; }
m uname; uname -s
if command -v ss >/dev/null 2>&1; then m ss; ss -tunapH 2>/dev/null; else
m tcp; cat /proc/net/tcp 2>/dev/null
m tcp6; cat /proc/net/tcp6 2>/dev/null
m udp; cat /proc/net/udp 2>/dev/null
m udp6; cat /proc/net/udp6 2>/dev/null
fi
m end
"#;

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ExecOutput {
    pub stdout: Vec<u8>,
    pub stderr: Vec<u8>,
    pub exit_status: Option<u32>,
    pub exit_signal: Option<String>,
}
impl ExecOutput {
    pub fn stdout_text(&self) -> String { String::from_utf8_lossy(&self.stdout).into_owned() }
    pub fn stderr_text(&self) -> String { String::from_utf8_lossy(&self.stderr).into_owned() }
    pub fn succeeded(&self) -> bool { self.exit_status.unwrap_or(0) == 0 && self.exit_signal.is_none() }
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct Stats {
    pub ok: bool, pub uptime: Duration, pub load: [f64;3], pub cpu_percent: f64,
    pub memory_used: u64, pub memory_total: u64, pub swap_used: u64, pub swap_total: u64,
    pub processes: Vec<Proc>, pub interfaces: Vec<Interface>, pub disks: Vec<Disk>,
    pub latency: Duration, pub latency_history_ms: Vec<f64>,
    pub rx_rate: f64, pub tx_rate: f64, pub rx_history: Vec<f64>, pub tx_history: Vec<f64>,
    pub busiest_interface: Option<String>,
}
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Proc { pub pid: u32, pub rss: u64, pub cpu_percent: f64, pub name: String }
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Disk { pub mount: String, pub available: u64, pub size: u64 }
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Interface { pub name: String, pub rx_rate: f64, pub tx_rate: f64, pub rx_history: Vec<f64>, pub tx_history: Vec<f64>, rx: u64, tx: u64 }
#[derive(Debug, Clone, Default, PartialEq)]
pub struct NetworkView { pub names: Vec<String>, pub automatic: bool, pub missing: Vec<String>, pub rx_rate: f64, pub tx_rate: f64, pub rx_history: Vec<f64>, pub tx_history: Vec<f64> }
#[derive(Debug, Clone, Default)]
pub struct StatsCollector { previous_cpu: Option<(u64,u64)>, interfaces: HashMap<String,Interface>, previous_at: Option<std::time::Instant>, latency_history_ms: Vec<f64> }

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Address { pub interface: String, pub address: String }
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct BlockDevice { pub name: String, pub size: u64, pub model: String }
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SystemInfo {
    pub hostname: String, pub os: String, pub kernel_os: String, pub kernel: String, pub architecture: String,
    pub cpu_model: String, pub logical_cpus: usize, pub physical_cores: usize,
    pub memory_total: u64, pub swap_total: u64, pub uptime: Duration,
    pub addresses: Vec<Address>, pub disks: Vec<BlockDevice>,
}
#[derive(Debug, Clone, Default, PartialEq)]
pub struct ProcessInfo {
    pub pid: u32, pub parent_pid: u32, pub user: String, pub rss: u64, pub cpu_percent: f64,
    pub state: Option<char>, pub name: String, pub args: String,
}
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SocketInfo {
    pub protocol: String, pub local: String, pub remote: String, pub state: String,
    pub pid: Option<u32>, pub process: String,
}
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct NetworkSnapshot { pub sockets: Vec<SocketInfo>, pub root: bool, pub from_proc: bool, pub unknown_processes: usize }
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct TraceHop { pub ttl: u8, pub ip: Option<String>, pub rtts_ms: Vec<u64> }
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct TraceResult { pub tool: String, pub no_next_trace: bool, pub hops: Vec<TraceHop>, pub complete: bool, pub error: Option<String> }

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MonitorError { NotConnected, NotLinux, InvalidTarget, NoTraceTool, Remote(String), OutputFormat }
impl std::fmt::Display for MonitorError {
    fn fmt(&self,f:&mut std::fmt::Formatter<'_>)->std::fmt::Result { match self {
        Self::NotConnected=>write!(f,"not connected"), Self::NotLinux=>write!(f,"not a Linux server"),
        Self::InvalidTarget=>write!(f,"invalid trace target"), Self::NoTraceTool=>write!(f,"no trace tool on the server"),
        Self::Remote(s)=>write!(f,"remote command failed: {s}"), Self::OutputFormat=>write!(f,"unexpected remote script output"),
    }}
}
impl std::error::Error for MonitorError {}
impl From<SshError> for MonitorError { fn from(e:SshError)->Self { Self::Remote(e.to_string()) } }

fn sections(output:&str)->BTreeMap<String,String>{
    let mut out=BTreeMap::new(); let mut current:Option<String>=None; let mut buf=String::new();
    for line in output.lines() {
        if let Some(rest)=line.strip_prefix(MARK).and_then(|v|v.strip_suffix("---")) {
            if let Some(name)=current.take(){out.insert(name,buf.trim_end().to_owned());}
            current=Some(rest.to_owned()); buf.clear();
        } else if current.is_some(){buf.push_str(line);buf.push('\n');}
    }
    if let Some(name)=current {out.insert(name,buf.trim_end().to_owned());}
    out
}
fn parse_uptime(s:&str)->Duration { s.split_whitespace().next().and_then(|v|v.parse::<f64>().ok()).map(|v|Duration::from_secs_f64(v.max(0.0))).unwrap_or_default() }
fn parse_memory(s:&str)->HashMap<String,u64>{
    s.lines().filter_map(|l|{let mut f=l.split_whitespace();let k=f.next()?.trim_end_matches(':').to_owned();let n=f.next()?.parse::<u64>().ok()?;Some((k,n.saturating_mul(1024)))}).collect()
}
fn parse_cpu(s:&str)->(u64,u64){
    let f:Vec<_>=s.split_whitespace().collect(); if f.first()!=Some(&"cpu") {return (0,0)}
    let mut idle=0u64;let mut total=0u64;
    for (i,v) in f.iter().skip(1).take(8).enumerate(){let n=v.parse::<u64>().unwrap_or(0);total=total.saturating_add(n);if i==3||i==4{idle=idle.saturating_add(n)}}
    (idle,total)
}
fn push_history(h:&mut Vec<f64>,v:f64){h.push(v);if h.len()>HISTORY_LEN{h.drain(..h.len()-HISTORY_LEN);}}
fn parse_interfaces(s:&str)->Vec<(String,u64,u64)>{
    s.lines().filter_map(|l|{let (name,rest)=l.split_once(':')?;let f:Vec<_>=rest.split_whitespace().collect();if f.len()<9{return None}Some((name.trim().to_owned(),f[0].parse().ok()?,f[8].parse().ok()?))}).collect()
}
fn parse_disks(s:&str)->Vec<Disk>{
    s.lines().filter_map(|l|{let f:Vec<_>=l.split_whitespace().collect();if f.len()<6||f[0]=="Filesystem"{return None}
        let size=f[1].parse::<u64>().ok()?.saturating_mul(1024);let avail=f[3].parse::<u64>().ok()?.saturating_mul(1024);
        if size==0{return None}Some(Disk{mount:f[5..].join(" "),available:avail,size})}).collect()
}
fn parse_top_procs(s:&str)->Vec<Proc>{
    s.lines().filter_map(|l|{let f:Vec<_>=l.split_whitespace().collect();if f.len()<3{return None}
        Some(Proc{pid:0,rss:f[0].parse::<u64>().unwrap_or(0).saturating_mul(1024),cpu_percent:f[1].parse().unwrap_or(0.0),name:f[2..].join(" ")})}).collect()
}
impl StatsCollector {
    pub fn parse(&mut self, output:&str, now:std::time::Instant)->Result<Stats,MonitorError>{
        let s=sections(output); if !s.contains_key("end"){return Err(MonitorError::OutputFormat)}
        let mut st=Stats::default(); st.ok=true; st.uptime=parse_uptime(s.get("uptime").map(String::as_str).unwrap_or(""));
        if let Some(load)=s.get("load"){for (i,v) in load.split_whitespace().take(3).enumerate(){st.load[i]=v.parse().unwrap_or(0.0)}}
        let (idle,total)=parse_cpu(s.get("cpu").map(String::as_str).unwrap_or(""));
        if let Some((pi,pt))=self.previous_cpu {if total>pt&&idle>=pi{st.cpu_percent=(1.0-(idle-pi) as f64/(total-pt) as f64)*100.0;}}
        self.previous_cpu=Some((idle,total));
        let mem=parse_memory(s.get("mem").map(String::as_str).unwrap_or(""));
        st.memory_total=*mem.get("MemTotal").unwrap_or(&0);let available=*mem.get("MemAvailable").unwrap_or(&st.memory_total);
        st.memory_used=st.memory_total.saturating_sub(available);st.swap_total=*mem.get("SwapTotal").unwrap_or(&0);
        st.swap_used=st.swap_total.saturating_sub(*mem.get("SwapFree").unwrap_or(&st.swap_total));
        let elapsed=self.previous_at.map(|p|now.saturating_duration_since(p).as_secs_f64()).unwrap_or(0.0);
        let mut next=HashMap::new();
        for (name,rx,tx) in parse_interfaces(s.get("net").map(String::as_str).unwrap_or("")){
            if next.contains_key(&name){continue}
            let old=self.interfaces.get(&name);
            let mut it=Interface{name:name.clone(),rx,tx,..Default::default()};
            if let Some(old)=old {it.rx_history=old.rx_history.clone();it.tx_history=old.tx_history.clone();if elapsed>0.0&&rx>=old.rx&&tx>=old.tx{it.rx_rate=(rx-old.rx) as f64/elapsed;it.tx_rate=(tx-old.tx) as f64/elapsed;}push_history(&mut it.rx_history,it.rx_rate);push_history(&mut it.tx_history,it.tx_rate);}
            next.insert(name,it.clone());st.interfaces.push(it);
        }
        st.interfaces.sort_by_key(|i|if i.name=="lo"{2}else if i.name.starts_with("veth"){1}else{0});
        self.interfaces=next;self.previous_at=Some(now);
        if let Some(b)=st.interfaces.iter().filter(|i|i.name!="lo").max_by_key(|i|i.rx.saturating_add(i.tx)){
            st.busiest_interface=Some(b.name.clone());st.rx_rate=b.rx_rate;st.tx_rate=b.tx_rate;st.rx_history=b.rx_history.clone();st.tx_history=b.tx_history.clone();
        }
        st.disks=parse_disks(s.get("disks").map(String::as_str).unwrap_or(""));
        st.processes=parse_top_procs(s.get("procs").map(String::as_str).unwrap_or(""));
        Ok(st)
    }
    pub fn net_view(st:&Stats,chosen:&[String])->NetworkView{
        let mut v=NetworkView::default();
        for n in chosen {if !st.interfaces.iter().any(|i|&i.name==n)&&!v.missing.contains(n){v.missing.push(n.clone())}}
        for i in &st.interfaces {if chosen.contains(&i.name){v.names.push(i.name.clone());v.rx_rate+=i.rx_rate;v.tx_rate+=i.tx_rate;sum_history(&mut v.rx_history,&i.rx_history);sum_history(&mut v.tx_history,&i.tx_history);}}
        if v.names.is_empty(){v.automatic=true;v.names=st.busiest_interface.iter().cloned().collect();v.rx_rate=st.rx_rate;v.tx_rate=st.tx_rate;v.rx_history=st.rx_history.clone();v.tx_history=st.tx_history.clone();}
        v
    }
}
fn sum_history(sum:&mut Vec<f64>,other:&[f64]){
    if other.len()>sum.len(){let mut n=vec![0.0;other.len()-sum.len()];n.extend_from_slice(sum);*sum=n;}
    let off=sum.len().saturating_sub(other.len());for (i,v) in other.iter().enumerate(){sum[off+i]+=v;}
}

impl SshClient {
    pub async fn read_stats(&self,collector:&mut StatsCollector,timeout:Duration)->Result<Stats,MonitorError>{
        let start=std::time::Instant::now();
        let out=self.exec_script("sh -s",STATS_SCRIPT.as_bytes(),timeout,4*1024*1024).await?;
        if !out.succeeded(){return Err(MonitorError::Remote(out.stderr_text()))}
        let mut st=collector.parse(&out.stdout_text(),std::time::Instant::now())?;
        st.latency=start.elapsed();push_history(&mut collector.latency_history_ms,st.latency.as_secs_f64()*1000.0);
        st.latency_history_ms=collector.latency_history_ms.clone();Ok(st)
    }
    pub async fn read_system_info(&self,timeout:Duration)->Result<SystemInfo,MonitorError>{
        let out=self.exec_script("sh -s",SYSINFO_SCRIPT.as_bytes(),timeout,2*1024*1024).await?;
        if !out.succeeded() && out.stdout.is_empty(){return Err(MonitorError::Remote(out.stderr_text()))}
        parse_system_info(&out.stdout_text())
    }
    pub async fn list_processes(&self,timeout:Duration)->Result<Vec<ProcessInfo>,MonitorError>{
        let out=self.exec_script("sh -s",PROCESS_SCRIPT.as_bytes(),timeout,32*1024*1024).await?;
        let s=sections(&out.stdout_text());if s.get("uname").map(|x|x.trim())!=Some("Linux"){return Err(MonitorError::NotLinux)}
        let ps=s.get("ps").ok_or(MonitorError::OutputFormat)?;
        Ok(ps.lines().filter_map(parse_process_line).collect())
    }
    pub async fn list_network_sockets(&self,timeout:Duration)->Result<NetworkSnapshot,MonitorError>{
        let out=self.exec_script("sh -s",NETWORK_SCRIPT.as_bytes(),timeout,16*1024*1024).await?;
        let s=sections(&out.stdout_text());if s.get("uname").map(|x|x.trim())!=Some("Linux"){return Err(MonitorError::NotLinux)}
        let mut snap=NetworkSnapshot::default();
        if let Some(ss)=s.get("ss"){for line in ss.lines(){if let Some(sock)=parse_ss_line(line){snap.sockets.push(sock)}}}
        else {snap.from_proc=true;for (proto,key) in [("tcp","tcp"),("tcp6","tcp6"),("udp","udp"),("udp6","udp6")]{if let Some(raw)=s.get(key){snap.sockets.extend(parse_proc_sockets(raw,proto.starts_with("tcp")));}}}
        snap.unknown_processes=snap.sockets.iter().filter(|x|x.pid.is_none()&&x.state!="TIME-WAIT").count();Ok(snap)
    }
    pub async fn trace_route(&self,target:&str,timeout:Duration)->Result<TraceResult,MonitorError>{
        if !valid_trace_target(target){return Err(MonitorError::InvalidTarget)}
        let quoted=format!("'{}'",target.replace("'","'\\''"));
        let script=format!(r#"export LC_ALL=C PATH="$PATH:/usr/local/bin:/usr/sbin:/sbin"
if command -v nexttrace >/dev/null 2>&1; then echo "---FINALLYSHELL:tool---nexttrace"; exec nexttrace --traceroute --raw -M -g en {quoted} </dev/null 2>&1; fi
if command -v traceroute >/dev/null 2>&1; then echo "---FINALLYSHELL:tool---traceroute"; exec traceroute -n -w 2 {quoted} </dev/null 2>&1; fi
if command -v tracepath >/dev/null 2>&1; then echo "---FINALLYSHELL:tool---tracepath"; exec tracepath -n {quoted} </dev/null 2>&1; fi
echo "---FINALLYSHELL:none---"
"#);
        let out=self.exec_script("sh -s",script.as_bytes(),timeout,2*1024*1024).await?;
        let text=out.stdout_text();let mut result=TraceResult::default();
        for line in text.lines(){
            if let Some(t)=line.strip_prefix("---FINALLYSHELL:tool---"){result.tool=t.to_owned();continue}
            if line.trim()=="---FINALLYSHELL:none---"{return Err(MonitorError::NoTraceTool)}
            if let Some(h)=parse_trace_hop(line){if let Some(old)=result.hops.iter_mut().find(|x|x.ttl==h.ttl){old.ip=h.ip;old.rtts_ms.extend(h.rtts_ms)}else{result.hops.push(h)}}
        }
        result.complete=true;if !out.succeeded()&&!result.hops.is_empty(){result.error=Some(out.stderr_text())}
        Ok(result)
    }
}

fn parse_process_line(line:&str)->Option<ProcessInfo>{
    let f:Vec<_>=line.split_whitespace().collect();if f.len()<7{return None}
    let pid=f[0].parse().ok()?;let parent_pid=f[1].parse().ok()?;
    Some(ProcessInfo{pid,parent_pid,user:f[2].to_owned(),rss:f[3].parse::<u64>().unwrap_or(0).saturating_mul(1024),
        cpu_percent:f[4].parse().unwrap_or(0.0),state:f[5].chars().next(),name:f.last()?.to_string(),args:f[6..].join(" ")})
}
fn parse_ss_line(line:&str)->Option<SocketInfo>{
    let f:Vec<_>=line.split_whitespace().collect();if f.len()<5{return None}
    let proto=if f[0].starts_with("tcp"){"tcp"}else if f[0].starts_with("udp"){"udp"}else{return None};
    let state=f[1].to_owned();let local=f[4].to_owned();let remote=f[5.min(f.len()-1)].to_owned();
    let mut pid=None;let mut process=String::new();
    if let Some(i)=line.find("pid="){let v=&line[i+4..];let n:String=v.chars().take_while(|c|c.is_ascii_digit()).collect();pid=n.parse().ok();}
    if let Some(i)=line.find("users:((\""){let v=&line[i+9..];process=v.split('"').next().unwrap_or("").to_owned();}
    Some(SocketInfo{protocol:proto.to_owned(),local,remote,state,pid,process})
}
fn parse_proc_sockets(raw:&str,tcp:bool)->Vec<SocketInfo>{
    raw.lines().skip(1).filter_map(|l|{
        let f:Vec<_>=l.split_whitespace().collect();if f.len()<4{return None}
        let local=decode_proc_endpoint(f[1])?;let remote=decode_proc_endpoint(f[2])?;
        let state=match f[3]{"0A"=>"LISTEN","01"=>"ESTAB","06"=>"TIME-WAIT","07"=>"CLOSE","0C"=>"NEW-SYN-RECV",_=>"UNKNOWN"};
        Some(SocketInfo{protocol:if tcp{"tcp"}else{"udp"}.into(),local,remote,state:state.into(),pid:None,process:String::new()})
    }).collect()
}
fn decode_proc_endpoint(s:&str)->Option<String>{
    let (addr,port)=s.split_once(':')?;let port=u16::from_str_radix(port,16).ok()?;
    let ip=if addr.len()==8 {let n=u32::from_str_radix(addr,16).ok()?;IpAddr::V4(Ipv4Addr::from(n.to_le_bytes()))}
    else if addr.len()==32 {let mut b=[0u8;16];for i in 0..4{let n=u32::from_str_radix(&addr[i*8..i*8+8],16).ok()?.to_le_bytes();b[i*4..i*4+4].copy_from_slice(&n);}IpAddr::V6(Ipv6Addr::from(b))}else{return None};
    Some(format!("{ip}:{port}"))
}
fn parse_trace_hop(line:&str)->Option<TraceHop>{
    let f:Vec<_>=line.split_whitespace().collect();let ttl=f.first()?.parse::<u8>().ok()?;
    if f.get(1)==Some(&"*"){return Some(TraceHop{ttl,ip:None,rtts_ms:Vec::new()})}
    let ip=f.iter().skip(1).find_map(|v|v.trim_matches(|c|c=='('||c==')').parse::<IpAddr>().ok()).map(|x|x.to_string());
    let rtts_ms=f.iter().filter_map(|v|v.trim_end_matches("ms").parse::<f64>().ok()).filter(|x|x.is_finite()&&*x>=0.0).map(|x|x.round() as u64).collect();
    Some(TraceHop{ttl,ip,rtts_ms})
}
pub fn valid_trace_target(s:&str)->bool{
    if s.is_empty()||s.len()>253||s.starts_with('-')||s.starts_with('.') {return false}
    if s.parse::<IpAddr>().is_ok(){return true}
    s.bytes().all(|c|c.is_ascii_alphanumeric()||c==b'.'||c==b'-')
}
fn parse_system_info(output:&str)->Result<SystemInfo,MonitorError>{
    let s=sections(output);if !s.contains_key("end"){return Err(MonitorError::OutputFormat)}
    let mut i=SystemInfo::default();i.hostname=s.get("hostname").map(|x|x.trim().to_owned()).unwrap_or_default();
    let u=s.get("uname").map(|x|x.lines().map(str::trim).collect::<Vec<_>>()).unwrap_or_default();
    i.kernel_os=u.first().unwrap_or(&"").to_string();i.kernel=u.get(1).unwrap_or(&"").to_string();i.architecture=u.get(2).unwrap_or(&"").to_string();
    let mut os=HashMap::new();if let Some(raw)=s.get("os"){for l in raw.lines(){if let Some((k,v))=l.split_once('='){os.insert(k,v.trim_matches('"').to_owned());}}}
    i.os=os.get("PRETTY_NAME").cloned().unwrap_or_else(||format!("{} {}",os.get("NAME").cloned().unwrap_or_default(),os.get("VERSION").cloned().unwrap_or_default()).trim().to_owned());
    if i.os.is_empty(){i.os=i.kernel_os.clone()}
    if let Some(cpu)=s.get("cpu"){let mut model=HashSet::new();let mut cores=HashSet::new();let mut logical=0;
        for l in cpu.lines(){if let Some((k,v))=l.split_once(':'){let k=k.trim();let v=v.trim();match k{"processor"=>logical+=1,"model name"|"Hardware"|"Model"|"Processor"=>{if !v.is_empty(){model.insert(v.to_owned());}},_=>{}}}}
        i.cpu_model=model.into_iter().next().unwrap_or_default();i.logical_cpus=logical;
    }
    let mem=parse_memory(s.get("mem").map(String::as_str).unwrap_or(""));i.memory_total=*mem.get("MemTotal").unwrap_or(&0);i.swap_total=*mem.get("SwapTotal").unwrap_or(&0);
    i.uptime=parse_uptime(s.get("uptime").map(String::as_str).unwrap_or(""));
    if let Some(a)=s.get("addr"){for l in a.lines(){let f:Vec<_>=l.split_whitespace().collect();if f.len()>=4&&f[0].parse::<u32>().is_ok(){let iface=f[1].trim_end_matches(':');if let Some(pos)=f.iter().position(|x|*x=="inet"||*x=="inet6"){if let Some(addr)=f.get(pos+1){i.addresses.push(Address{interface:iface.to_owned(),address:(*addr).to_owned()});}}}}}
    if let Some(d)=s.get("disks"){for l in d.lines(){let f:Vec<_>=l.split_whitespace().collect();if f.len()>=2{if let Ok(sectors)=f[1].parse::<u64>(){i.disks.push(BlockDevice{name:f[0].to_owned(),size:sectors.saturating_mul(512),model:f.get(2..).unwrap_or(&[]).join(" ")});}}}}
    Ok(i)
}
