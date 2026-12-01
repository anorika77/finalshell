use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use std::{collections::HashSet, fs, io, path::{Path, PathBuf}, sync::{Mutex, atomic::{AtomicU64, Ordering}}, time::{SystemTime, UNIX_EPOCH}};

pub const QUICK_COMMANDS_VERSION: u64 = 1;
pub const MAX_HISTORY_BYTES: usize = 10 * 1024 * 1024;
pub const COMMAND_EDITOR_FILE: &str = "commandeditor.txt";
static IDS: AtomicU64 = AtomicU64::new(0);
static TEMPS: AtomicU64 = AtomicU64::new(0);
static HISTORY_LOCK: Mutex<()> = Mutex::new(());

fn id(prefix: &str) -> String {
    let time = SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default().as_nanos();
    format!("{prefix}{time}{}", IDS.fetch_add(1, Ordering::Relaxed))
}
fn atomic_write(path: &Path, bytes: &[u8]) -> io::Result<()> {
    let parent = path.parent().unwrap_or_else(|| Path::new("."));
    fs::create_dir_all(parent)?;
    let name = path.file_name().and_then(|v| v.to_str()).unwrap_or("data");
    let tmp = parent.join(format!(".{name}.{}.{}.tmp", std::process::id(), TEMPS.fetch_add(1, Ordering::Relaxed)));
    let result = (|| {
        fs::write(&tmp, bytes)?;
        #[cfg(windows)]
        if path.exists() { fs::remove_file(path)?; }
        fs::rename(&tmp, path)
    })();
    if result.is_err() { let _ = fs::remove_file(tmp); }
    result
}
fn default_true() -> bool { true }
fn default_version() -> u64 { QUICK_COMMANDS_VERSION }

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct QuickGroup {
    #[serde(default)] pub id: String,
    #[serde(default)] pub name: String,
    #[serde(flatten)] pub extra: Map<String, Value>,
}
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct QuickCommand {
    #[serde(default)] pub id: String,
    #[serde(default, skip_serializing_if = "String::is_empty")] pub group: String,
    #[serde(default)] pub name: String,
    #[serde(default)] pub text: String,
    #[serde(default = "default_true")] pub enter: bool,
    #[serde(flatten)] pub extra: Map<String, Value>,
}
impl Default for QuickCommand {
    fn default() -> Self { Self { id:String::new(), group:String::new(), name:String::new(), text:String::new(), enter:true, extra:Map::new() } }
}
impl QuickCommand {
    pub fn title(&self) -> String {
        if !self.name.trim().is_empty() { return self.name.trim().to_owned(); }
        quick_command_lines(&self.text).into_iter().map(|s| s.trim().to_owned()).find(|s| !s.is_empty()).unwrap_or_default()
    }
}
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct QuickCommands {
    #[serde(default = "default_version")] pub version: u64,
    #[serde(default)] pub groups: Vec<QuickGroup>,
    #[serde(default)] pub commands: Vec<QuickCommand>,
    #[serde(flatten)] pub extra: Map<String, Value>,
}
impl Default for QuickCommands {
    fn default() -> Self { Self { version:QUICK_COMMANDS_VERSION, groups:Vec::new(), commands:Vec::new(), extra:Map::new() } }
}
impl QuickCommands {
    pub fn parse(data: &[u8]) -> Result<Self, serde_json::Error> {
        if data.iter().all(u8::is_ascii_whitespace) || data == b"null" { return Ok(Self::default()); }
        let mut result: Self = serde_json::from_slice(data)?;
        result.normalize();
        Ok(result)
    }
    pub fn normalize(&mut self) {
        self.version = self.version.max(QUICK_COMMANDS_VERSION);
        let mut seen = HashSet::new();
        for group in &mut self.groups {
            if group.id.is_empty() || !seen.insert(group.id.clone()) { group.id = id("g"); seen.insert(group.id.clone()); }
        }
        for command in &mut self.commands {
            if command.id.is_empty() || !seen.insert(command.id.clone()) { command.id = id("c"); seen.insert(command.id.clone()); }
        }
    }
    pub fn load(root: impl AsRef<Path>) -> io::Result<Self> {
        let path = root.as_ref().join("quickcommands.json");
        let data = match fs::read(&path) { Ok(v)=>v, Err(e) if e.kind()==io::ErrorKind::NotFound=>return Ok(Self::default()), Err(e)=>return Err(e) };
        match Self::parse(&data) {
            Ok(v)=>Ok(v),
            Err(e)=>{
                let stamp=SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default().as_secs();
                let broken=root.as_ref().join(format!("quickcommands.json.broken-{stamp}"));
                atomic_write(&broken,&data)?;
                Err(io::Error::new(io::ErrorKind::InvalidData,format!("{}: {e} (copied to {})",path.display(),broken.display())))
            }
        }
    }
    pub fn save(&self, root: impl AsRef<Path>) -> io::Result<()> {
        let mut value=self.clone(); value.normalize();
        let mut bytes=serde_json::to_vec_pretty(&value).map_err(|e|io::Error::new(io::ErrorKind::InvalidData,e))?;
        bytes.push(b'\n'); atomic_write(&root.as_ref().join("quickcommands.json"),&bytes)
    }
    pub fn group(&self, key:&str)->Option<&QuickGroup>{ if key.is_empty(){None}else{self.groups.iter().find(|g|g.id==key)} }
    pub fn command(&self,key:&str)->Option<&QuickCommand>{self.commands.iter().find(|c|c.id==key)}
    pub fn add_group(&mut self,name:impl Into<String>)->String{
        let key=id("g"); self.groups.push(QuickGroup{id:key.clone(),name:name.into(),extra:Map::new()}); key
    }
    pub fn remove_group(&mut self,key:&str)->bool{
        let Some(i)=self.groups.iter().position(|g|g.id==key) else{return false};
        self.groups.remove(i); for c in &mut self.commands{if c.group==key{c.group.clear();}} true
    }
    pub fn in_group(&self,key:&str)->Vec<&QuickCommand>{self.commands.iter().filter(|c|c.group==key).collect()}
    pub fn add_command(&mut self,mut c:QuickCommand,after:Option<&str>)->String{
        c.id=id("c"); let key=c.id.clone();
        let at=after.and_then(|v|self.commands.iter().position(|x|x.id==v)).map(|v|v+1).unwrap_or(self.commands.len());
        self.commands.insert(at,c); key
    }
    pub fn remove_command(&mut self,key:&str)->bool{
        let Some(i)=self.commands.iter().position(|c|c.id==key) else{return false}; self.commands.remove(i); true
    }
    pub fn move_command(&mut self,key:&str,target:Option<&str>)->bool{
        let Some(from)=self.commands.iter().position(|c|c.id==key) else{return false};
        if target==Some(key){return false}
        let c=self.commands.remove(from);
        let at=match target{None=>self.commands.len(),Some(t)=>match self.commands.iter().position(|x|x.id==t){Some(i)=>if i>=from{i+1}else{i},None=>{self.commands.insert(from,c);return false}}};
        if at==from{self.commands.insert(from,c);return false}
        self.commands.insert(at,c); true
    }
}
pub fn quick_command_lines(text:&str)->Vec<String>{
    let normalized=text.replace("\r\n","\n").replace('\r',"\n");
    let value=normalized.trim_end_matches('\n');
    if value.trim().is_empty(){Vec::new()}else{value.split('\n').map(str::to_owned).collect()}
}
pub fn keepable_command(s:&str)->bool{!s.trim().is_empty()&&!has_control(s,true)}
pub fn has_control(s:&str,allow_tab:bool)->bool{s.chars().any(|c|{let n=c as u32;(n<32&&!(allow_tab&&c=='\t'))||(127..=159).contains(&n)})}
pub fn add_command_history(list:&mut Vec<String>,command:&str){list.retain(|s|s!=command);list.push(command.to_owned());}
pub fn dedupe_history(items:impl IntoIterator<Item=String>)->Vec<String>{
    let mut seen=HashSet::new();let mut out=Vec::new();
    for s in items.into_iter().rev(){if seen.insert(s.clone()){out.push(s);}}
    out.reverse();out
}
pub fn trim_history(mut list:Vec<String>,limit:usize)->Vec<String>{
    let mut size:usize=list.iter().map(|s|s.len()+1).sum();let mut first=0;
    while size>limit&&first<list.len(){size=size.saturating_sub(list[first].len()+1);first+=1;}
    list.drain(..first);list
}
fn history_name(id:&str)->String{
    let mut out=String::new();
    for(i,b)in id.as_bytes().iter().copied().enumerate(){match b{
        b'a'..=b'z'|b'A'..=b'Z'|b'0'..=b'9'|b'-'|b'_'=>out.push(b as char),
        b'.' if i>0=>out.push('.'),_=>out.push_str(&format!("%{b:02x}"))
    }} out
}
fn history_path(root:&Path,id:&str)->PathBuf{root.join("history").join(format!("{}.txt",history_name(id)))}
fn read_history(path:&Path)->io::Result<Vec<String>>{
    let data=match fs::read(path){Ok(v)=>v,Err(e)if e.kind()==io::ErrorKind::NotFound=>return Ok(Vec::new()),Err(e)=>return Err(e)};
    Ok(dedupe_history(String::from_utf8_lossy(&data).lines().map(|s|s.trim_end_matches('\r').to_owned()).filter(|s|keepable_command(s))))
}
pub fn load_history(root:impl AsRef<Path>,host:&str)->io::Result<Vec<String>>{
    let _guard=HISTORY_LOCK.lock().unwrap_or_else(|e|e.into_inner());read_history(&history_path(root.as_ref(),host))
}
pub fn add_history(root:impl AsRef<Path>,host:&str,command:&str)->io::Result<()>{
    if !keepable_command(command){return Ok(())}
    let _guard=HISTORY_LOCK.lock().unwrap_or_else(|e|e.into_inner());
    let path=history_path(root.as_ref(),host);let mut list=read_history(&path)?;
    add_command_history(&mut list,command);let list=trim_history(list,MAX_HISTORY_BYTES);
    let mut bytes=Vec::new();for s in list{bytes.extend_from_slice(s.as_bytes());bytes.push(b'\n');}
    atomic_write(&path,&bytes)
}
pub fn delete_history(root:impl AsRef<Path>,host:&str)->io::Result<()>{
    let _guard=HISTORY_LOCK.lock().unwrap_or_else(|e|e.into_inner());
    match fs::remove_file(history_path(root.as_ref(),host)){Ok(())=>Ok(()),Err(e)if e.kind()==io::ErrorKind::NotFound=>Ok(()),Err(e)=>Err(e)}
}
pub fn clear_all_history(root:impl AsRef<Path>)->io::Result<()>{
    let _guard=HISTORY_LOCK.lock().unwrap_or_else(|e|e.into_inner());
    match fs::remove_dir_all(root.as_ref().join("history")){Ok(())=>Ok(()),Err(e)if e.kind()==io::ErrorKind::NotFound=>Ok(()),Err(e)=>Err(e)}
}
pub fn parse_shell_history(data:&[u8],zsh:bool)->Vec<String>{
    let bytes=if zsh{unmetafy(data)}else{data.to_vec()};let text=String::from_utf8_lossy(&bytes);
    let mut out=Vec::new();let mut continuation=false;
    for raw in text.lines(){let line=raw.trim_end_matches('\r');let was=continuation;
        continuation=line.ends_with('\\')&&!line.ends_with("\\\\");
        if was||continuation||is_timestamp(line){continue}
        let command=zsh_command(line).unwrap_or(line);if keepable_command(command){out.push(command.to_owned());}
    }dedupe_history(out)
}
fn is_timestamp(s:&str)->bool{s.strip_prefix('#').is_some_and(|v|!v.is_empty()&&v.bytes().all(|b|b.is_ascii_digit()))}
fn zsh_command(s:&str)->Option<&str>{
    let rest=s.strip_prefix(": ")?;let(meta,cmd)=rest.split_once(';')?;let(start,elapsed)=meta.split_once(':')?;
    if start.is_empty()||elapsed.is_empty()||!start.bytes().all(|b|b.is_ascii_digit())||!elapsed.bytes().all(|b|b.is_ascii_digit()){None}else{Some(cmd)}
}
fn unmetafy(data:&[u8])->Vec<u8>{
    if !data.contains(&0x83){return data.to_vec()}
    let mut out=Vec::with_capacity(data.len());let mut i=0;
    while i<data.len(){if data[i]==0x83&&i+1<data.len(){i+=1;out.push(data[i]^0x20);}else{out.push(data[i]);}i+=1;}out
}
#[derive(Debug,Clone,Copy,PartialEq,Eq)]
pub struct UnclosedQuote;
impl std::fmt::Display for UnclosedQuote{fn fmt(&self,f:&mut std::fmt::Formatter<'_>)->std::fmt::Result{f.write_str("unclosed quote")}}
impl std::error::Error for UnclosedQuote{}
pub fn split_command_line(line:&str,windows:bool)->Result<Vec<String>,UnclosedQuote>{
    let chars:Vec<char>=line.chars().collect();let mut words=Vec::new();let mut word=String::new();let mut in_word=false;let mut quote=None;let mut i=0;
    while i<chars.len(){let c=chars[i];let next=|set:&str|!windows&&i+1<chars.len()&&(set.is_empty()||set.contains(chars[i+1])||chars[i+1]=='\x60');
        match quote{
            Some('\'')=>if c=='\''{quote=None}else{word.push(c)},
            Some('"')=>match c{'"'=>quote=None,'\\' if next("\"\\$")=>{i+=1;word.push(chars[i]);},_=>word.push(c)},
            _=>match c{
                '\''|'"'=>{quote=Some(c);in_word=true},
                '\\' if next("")=>{i+=1;word.push(chars[i]);in_word=true},
                c if c.is_whitespace()=>if in_word{words.push(std::mem::take(&mut word));in_word=false},
                _=>{word.push(c);in_word=true}
            }
        }i+=1;
    }
    if quote.is_some(){return Err(UnclosedQuote)}if in_word{words.push(word)}Ok(words)
}
pub fn load_command_editor_text(root:impl AsRef<Path>)->io::Result<String>{
    match fs::read(root.as_ref().join(COMMAND_EDITOR_FILE)){Ok(v)=>Ok(String::from_utf8_lossy(&v).into_owned()),Err(e)if e.kind()==io::ErrorKind::NotFound=>Ok(String::new()),Err(e)=>Err(e)}
}
pub fn save_command_editor_text(root:impl AsRef<Path>,text:&str)->io::Result<()>{atomic_write(&root.as_ref().join(COMMAND_EDITOR_FILE),text.as_bytes())}
