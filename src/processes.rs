//! Linux process listing, details, safe signalling and coding-agent detection.
use std::{collections::HashMap,time::Duration};
use crate::ssh::SshClient;
const MARK:&str="---FINALLYSHELL:";
const SCRIPT:&str=r#"export LC_ALL=C
m() { echo "---FINALLYSHELL:$1---"; }
m self; echo $$
m uname; uname -s
m cpu; grep '^cpu' /proc/stat 2>/dev/null
m ps; ps -eo pid=,ppid=,user:32=,rss=,pcpu=,args= 2>/dev/null || ps -o pid=,ppid=,user=,rss=,args= 2>/dev/null
m stat; cat /proc/[0-9]*/stat 2>/dev/null
m exe; ls -l /proc/[0-9]*/exe 2>/dev/null
m end
"#;
#[derive(Debug,Clone,Default,PartialEq)]
pub struct Process{pub pid:u32,pub ppid:u32,pub user:String,pub rss:u64,pub cpu_percent:f64,pub name:String,pub args:String,pub path:String,pub state:Option<char>,pub start:u64}
#[derive(Debug,Clone,Default,PartialEq,Eq)]
pub struct EnvVar{pub name:String,pub value:String}
#[derive(Debug,Clone,Default,PartialEq,Eq)]
pub struct ProcessDetails{pub pid:u32,pub name:String,pub user:String,pub state:Option<char>,pub start:u64,pub args:Vec<String>,pub path:String,pub cwd:String,pub env:Vec<EnvVar>,pub path_denied:bool,pub cwd_denied:bool,pub env_denied:bool}
#[derive(Debug,Clone,PartialEq,Eq)]
pub enum ProcessError{NotLinux,ScriptOutput,NoProcess,BadSignal,Signal(String),Remote(String)}
impl std::fmt::Display for ProcessError{fn fmt(&self,f:&mut std::fmt::Formatter<'_>)->std::fmt::Result{match self{Self::NotLinux=>write!(f,"Linux required"),Self::ScriptOutput=>write!(f,"unexpected process output"),Self::NoProcess=>write!(f,"process no longer exists"),Self::BadSignal=>write!(f,"invalid signal"),Self::Signal(s)|Self::Remote(s)=>write!(f,"{s}")}}}
impl std::error::Error for ProcessError{}
impl From<crate::ssh::SshError> for ProcessError{fn from(e:crate::ssh::SshError)->Self{Self::Remote(e.to_string())}}
#[derive(Debug,Clone,Copy,Hash,PartialEq,Eq)]struct Key{pid:u32,start:u64}
#[derive(Debug,Clone,Default)]pub struct ProcessLister{total:u64,ticks:HashMap<Key,u64>}
#[derive(Debug)]struct Stat{name:String,state:Option<char>,ticks:u64,start:u64}
fn sections(s:&str)->HashMap<String,String>{let mut m=HashMap::new();let(mut key,mut buf)=(None,String::new());for l in s.lines(){if let Some(k)=l.strip_prefix(MARK).and_then(|x|x.strip_suffix("---")){if let Some(k)=key.take(){m.insert(k,buf.trim_end().to_owned());}key=Some(k.to_owned());buf.clear()}else if key.is_some(){buf.push_str(l);buf.push('\n')}}if let Some(k)=key{m.insert(k,buf.trim_end().to_owned());}m}
fn fields_n(mut s:&str,n:usize)->(Vec<String>,String){let mut v=vec![];while v.len()<n{s=s.trim_start_matches([' ','\t']);if s.is_empty(){return(v,String::new())}if let Some(i)=s.find([' ','\t']){v.push(s[..i].into());s=&s[i..]}else{v.push(s.into());return(v,String::new())}}(v,s.trim().into())}
fn size(s:&str)->u64{let Some(c)=s.chars().last()else{return 0};let(m,n)=match c.to_ascii_lowercase(){'k'=>(1024.0,&s[..s.len()-1]),'m'=>(1048576.0,&s[..s.len()-1]),'g'=>(1073741824.0,&s[..s.len()-1]),'t'=>(1099511627776.0,&s[..s.len()-1]),_=>(1024.0,s)};n.parse::<f64>().ok().filter(|x|x.is_finite()&&*x>=0.0).map(|x|(x*m)as u64).unwrap_or(0)}
fn parse_stat(s:&str)->Option<(u32,Stat)>{let a=s.find('(')?;let b=s.rfind(')')?;let pid=s[..a].trim().parse().ok()?;let f:Vec<_>=s[b+1..].split_whitespace().collect();if f.len()<20{return None}Some((pid,Stat{name:s[a+1..b].into(),state:f[0].chars().next(),ticks:f[11].parse::<u64>().unwrap_or(0).saturating_add(f[12].parse::<u64>().unwrap_or(0)),start:f[19].parse().unwrap_or(0)}))}
fn arg_name(s:&str)->String{if s.starts_with('[')&&s.ends_with(']'){return s[1..s.len()-1].into()}s.split_whitespace().next().unwrap_or("").rsplit('/').next().unwrap_or("").into()}
impl ProcessLister{
 pub fn parse(&mut self,out:&str)->Result<Vec<Process>,ProcessError>{let s=sections(out);if !s.contains_key("end"){return Err(ProcessError::ScriptOutput)}if s.get("uname").is_some_and(|x|!x.trim().is_empty()&&x.trim()!="Linux"){return Err(ProcessError::NotLinux)}
 let selfpid=s.get("self").and_then(|x|x.trim().parse::<u32>().ok()).unwrap_or(0);let mut ps=vec![];
 for l in s.get("ps").map(String::as_str).unwrap_or("").lines(){let(f,rest)=fields_n(l,5);if f.len()<4{continue}let(Ok(pid),Ok(ppid))=(f[0].parse::<u32>(),f[1].parse::<u32>())else{continue};let(mut cpu,mut args)=(0.0,rest);if f.len()==5{if let Ok(n)=f[4].parse::<f64>(){cpu=n}else{args=format!("{} {}",f[4],rest).trim().into()}}ps.push(Process{pid,ppid,user:f[2].clone(),rss:size(&f[3]),cpu_percent:cpu,name:arg_name(&args),args,..Default::default()})}
 let stats:HashMap<_,_>=s.get("stat").into_iter().flat_map(|x|x.lines()).filter_map(parse_stat).collect();let mut exes=HashMap::new();for l in s.get("exe").map(String::as_str).unwrap_or("").lines(){if let Some(i)=l.find(" /proc/"){if let Some((p,v))=l[i+7..].split_once("/exe -> "){if let Ok(p)=p.parse(){exes.insert(p,v.to_owned());}}}}
 let(mut total,mut cpus)=(0u64,0usize);for l in s.get("cpu").map(String::as_str).unwrap_or("").lines(){let f:Vec<_>=l.split_whitespace().collect();if f.first()==Some(&"cpu"){for x in f.iter().skip(1).take(8){total=total.saturating_add(x.parse::<u64>().unwrap_or(0))}}else if f.first().is_some_and(|x|x.starts_with("cpu")){cpus+=1}}
 let elapsed=if self.ticks.is_empty()||total<=self.total{0.0}else{(total-self.total)as f64/cpus.max(1)as f64};let mut next=HashMap::new();
 ps.retain_mut(|p|{if selfpid!=0&&(p.pid==selfpid||p.ppid==selfpid){return false}if let Some(st)=stats.get(&p.pid){p.name=st.name.clone();p.state=st.state;p.start=st.start;let k=Key{pid:p.pid,start:st.start};next.insert(k,st.ticks);if elapsed>0.0{if let Some(old)=self.ticks.get(&k){if st.ticks>=*old{p.cpu_percent=100.0*(st.ticks-*old)as f64/elapsed}}}}p.path=exes.get(&p.pid).cloned().unwrap_or_default();true});self.total=total;self.ticks=next;Ok(ps)}
 pub async fn refresh(&mut self,c:&SshClient,t:Duration)->Result<Vec<Process>,ProcessError>{let o=c.exec_script("sh -s",SCRIPT.as_bytes(),t,32*1024*1024).await?;if !o.succeeded()&&!o.stdout_text().contains(&format!("{MARK}end---")){return Err(ProcessError::Remote(o.stderr_text()))}self.parse(&o.stdout_text())}
}
fn nul(s:&str)->Vec<String>{s.trim_end_matches('\0').split('\0').filter(|x|!x.is_empty()).map(str::to_owned).collect()}
fn details_script(pid:u32)->String{format!(r#"export LC_ALL=C
m() {{ echo "{MARK}$1---"; }}
x() {{ n=$1; shift; m "$n"; if "$@" 2>/dev/null; then echo; m "$n:ok"; else echo; m "$n:fail"; fi; }}
m uname; uname -s
[ -d /proc/{pid} ] || {{ m gone; m end; exit 0; }}
x stat cat /proc/{pid}/stat
x owner ls -ld /proc/{pid}
x cmdline cat /proc/{pid}/cmdline
x exe readlink /proc/{pid}/exe
x cwd readlink /proc/{pid}/cwd
x environ cat /proc/{pid}/environ
m end
"#)}
pub fn parse_details(pid:u32,out:&str)->Result<ProcessDetails,ProcessError>{let s=sections(out);if !s.contains_key("end"){return Err(ProcessError::ScriptOutput)}if s.get("uname").map(|x|x.trim())!=Some("Linux"){return Err(ProcessError::NotLinux)}if s.contains_key("gone"){return Err(ProcessError::NoProcess)}let read=|k:&str|(s.get(k).cloned().unwrap_or_default(),s.contains_key(&format!("{k}:ok")));let(raw,ok)=read("stat");if !ok{return Err(ProcessError::NoProcess)}let mut d=ProcessDetails{pid,..Default::default()};if let Some((_,v))=parse_stat(raw.trim()){d.name=v.name;d.state=v.state;d.start=v.start}let(owner,ok)=read("owner");if ok{let f:Vec<_>=owner.split_whitespace().collect();if f.len()>2{d.user=f[2].into()}}let(v,_)=read("cmdline");d.args=nul(&v);let(v,ok)=read("exe");d.path=v.trim().into();let(v,ok2)=read("cwd");d.cwd=v.trim().into();let(v,ok3)=read("environ");let kernel=d.args.is_empty();d.path_denied=!ok&&!kernel;d.cwd_denied=!ok2&&!kernel;d.env_denied=!ok3;for kv in nul(&v){let(n,v)=kv.split_once('=').unwrap_or((&kv,""));d.env.push(EnvVar{name:n.into(),value:v.into()})}Ok(d)}
impl SshClient{
 pub async fn process_details(&self,pid:u32,t:Duration)->Result<ProcessDetails,ProcessError>{if pid==0{return Err(ProcessError::NoProcess)}let o=self.exec_script("sh -s",details_script(pid).as_bytes(),t,4*1024*1024).await?;parse_details(pid,&o.stdout_text())}
 pub async fn signal_process(&self,pid:u32,start:u64,sig:&str,t:Duration)->Result<(),ProcessError>{if pid==0||!["TERM","KILL","HUP","INT","STOP","CONT"].contains(&sig){return Err(ProcessError::BadSignal)}let check=if start==0{String::new()}else{format!("s=$(cat /proc/{pid}/stat 2>/dev/null) || gone\ns=$(printf '%s' \\"$s\\" | sed 's/^.*) //')\nset -- $s\n[ \\"$1\\" != Z ] && [ \\"$20\\" = {start} ] || gone\n")};let script=format!("export LC_ALL=C\ngone() {{ echo \\"{MARK}gone---\\"; exit 3; }}\n{check}kill -{sig} {pid} 2>&1\n");let o=self.exec_script("sh -s",script.as_bytes(),t,65536).await?;if o.stdout_text().contains(&format!("{MARK}gone---")){return Err(ProcessError::NoProcess)}if !o.succeeded(){return Err(ProcessError::Signal(o.stdout_text()+&o.stderr_text()))}Ok(())}
 pub async fn process_running(&self,pid:u32,start:u64,t:Duration)->Result<bool,ProcessError>{if pid==0{return Ok(false)}let script=format!("cat /proc/{pid}/stat 2>/dev/null; echo \\"{MARK}end---\\"\\n");let o=self.exec_script("sh -s",script.as_bytes(),t,65536).await?;if !o.stdout_text().contains(&format!("{MARK}end---")){return Err(ProcessError::ScriptOutput)}Ok(o.stdout_text().lines().find_map(parse_stat).is_some_and(|(_,s)|s.state!=Some('Z')&&(start==0||s.start==start)))}
}
#[derive(Debug,Clone,PartialEq,Eq)]pub struct Agent{pub name:&'static str,pub icon:Option<&'static str>}
const AGENTS:&[(&str,&str,&[&str])]=&[("Claude Code","claudecode",&["claude","@anthropic-ai/claude-code"]),("Codex","codex",&["codex","@openai/codex"]),("Gemini CLI","geminicli",&["gemini","@google/gemini-cli"]),("pi","pi",&["pi","@mariozechner/pi-coding-agent"]),("opencode","opencode",&["opencode","opencode-ai"]),("Amp","amp",&["amp","@sourcegraph/amp"]),("Cursor CLI","cursor",&["cursor-agent"]),("GitHub Copilot CLI","githubcopilot",&["copilot","@github/copilot"]),("Qwen Code","qwen",&["qwen","@qwen-code/qwen-code"]),("Goose","goose",&["goose"]),("Kimi CLI","kimi",&["kimi"]),("Kiro CLI","kiro",&["kiro-cli"]),("Aider","",&["aider","aider-chat"]),("Crush","",&["crush"]),("Droid","",&["droid"]),("Auggie","",&["auggie","@augmentcode/auggie"])];
pub fn find_agent(comm:&str,args:&[String])->Option<Agent>{let mut names=vec![comm.to_owned()];if let Some(p)=args.first(){names.push(p.rsplit('/').next().unwrap_or(p).into());for a in args.iter().skip(1){if a.starts_with('-'){continue}names.push(a.rsplit('/').next().unwrap_or(a).trim_end_matches(".js").into());break}}for n in names{for(name,icon,aliases)in AGENTS{if aliases.contains(&n.as_str()){return Some(Agent{name,icon:if icon.is_empty(){None}else{Some(icon)}})}}}None}

#[derive(Debug,Clone,Default,PartialEq,Eq)]
pub struct ShellState{pub directory:String,pub command:String,pub args:Vec<String>,pub agent:Option<Agent>}
#[derive(Debug,Clone,Copy,Default,PartialEq,Eq)]
pub struct ShellPick{pub index:usize,pub count:usize}
const SHELL_SCRIPT:&str=r#"export LC_ALL=C
: "$pane" "$panes"
p=$$
while :; do
 read -r comm 2>/dev/null </proc/$p/comm || exit 0
 case $comm in sshd*|dropbear*) break;; esac
 read -r s 2>/dev/null </proc/$p/stat || exit 0
 s=$(printf '%s' "$s" | sed 's/^.*) //')
 set -- $s
 [ "$2" -gt 1 ] 2>/dev/null || exit 0
 p=$2
done
kids=$(cat /proc/$p/task/*/children 2>/dev/null)
if [ -z "$kids" ]; then
 for f in /proc/[0-9]*/stat; do
  read -r s 2>/dev/null <$f || continue
  s=$(printf '%s' "$s" | sed 's/^.*) //')
  set -- $s
  [ "$2" = "$p" ] || continue
  c=$(printf '%s' "$f" | sed 's#^/proc/##;s#/stat$##')
  kids="$kids $c"
 done
fi
n=0; chosen=
for c in $kids; do
 read -r s 2>/dev/null </proc/$c/stat || continue
 s=$(printf '%s' "$s" | sed 's/^.*) //')
 set -- $s
 [ "$5" = 0 ] && continue
 n=$((n+1))
 if [ "$n" = "$pane" ]; then chosen="$c $6"; fi
done
[ "$n" = "$panes" ] || exit 0
set -- $chosen
[ "$#" = 2 ] || exit 0
shell=$1; fg=$2
d=$(readlink /proc/$fg/cwd 2>/dev/null)
[ -n "$d" ] || d=$(readlink /proc/$shell/cwd 2>/dev/null)
echo "---FINALLYSHELL:dir---"
printf '%s\n' "$d"
echo "---FINALLYSHELL:fg---"
read -r comm 2>/dev/null </proc/$fg/comm
printf '%s\n' "$comm"
dd if=/proc/$fg/cmdline bs=4096 count=1 2>/dev/null | tr '\0' '\n'
"#;
pub fn parse_shell_state(output:&str)->ShellState{
 let Some((_,rest))=output.split_once("---FINALLYSHELL:dir---\n") else{return ShellState::default()};
 let(dir,fg)=rest.split_once("---FINALLYSHELL:fg---\n").unwrap_or((rest,""));
 let d=dir.trim_end_matches('\n');
 let directory=if d.starts_with('/')&&!d.ends_with(" (deleted)")&&!d.contains('\n'){d.to_owned()}else{String::new()};
 let mut lines=fg.lines();let command=lines.next().unwrap_or("").to_owned();let args:Vec<String>=lines.map(str::to_owned).collect();
 let agent=find_agent(&command,&args);
 ShellState{directory,command,args,agent}
}
impl SshClient{
 pub async fn shell_state(&self,pick:ShellPick,timeout:Duration)->Result<ShellState,ProcessError>{
  let p=if pick.index==0||pick.count==0||pick.index>pick.count{ShellPick{index:1,count:1}}else{pick};
  let script=format!("pane={} panes={}\n{}",p.index,p.count,SHELL_SCRIPT);
  let out=self.exec_script("sh -s",script.as_bytes(),timeout,16384).await?;
  Ok(parse_shell_state(&out.stdout_text()))
 }
}
