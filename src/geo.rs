use serde::{Deserialize,Serialize};
use std::{collections::HashMap,net::IpAddr,path::{Path,PathBuf},sync::Mutex,time::{Duration,SystemTime,UNIX_EPOCH}};
#[derive(Debug,Clone,Default,PartialEq,Eq,Serialize,Deserialize)]
pub struct Location {#[serde(default,skip_serializing_if="String::is_empty")]pub country:String,#[serde(default,skip_serializing_if="String::is_empty")]pub region:String,#[serde(default,skip_serializing_if="String::is_empty")]pub city:String,#[serde(default,skip_serializing_if="String::is_empty")]pub isp:String}
impl Location{
 pub fn complete(&self)->bool{!self.city.is_empty()&&!self.isp.is_empty()}
 pub fn fill(&self,other:&Self)->Self{Self{country:if self.country.is_empty(){other.country.clone()}else{self.country.clone()},region:if self.region.is_empty(){other.region.clone()}else{self.region.clone()},city:if self.city.is_empty(){other.city.clone()}else{self.city.clone()},isp:if self.isp.is_empty(){other.isp.clone()}else{self.isp.clone()}}}
 pub fn display(&self)->String{let mut v=Vec::new();for s in [&self.country,&self.region,&self.city,&self.isp]{if !s.is_empty()&&v.last().map(|x:&&str|*x!=s).unwrap_or(true){v.push(s.as_str())}}v.join(" ")}
}
pub fn is_lan(ip:IpAddr)->bool{match ip{
 IpAddr::V4(v)=>{let o=v.octets();v.is_private()||v.is_loopback()||v.is_link_local()||v.is_unspecified()||v.is_multicast()||(o[0]==100&&(64..=127).contains(&o[1]))}
 IpAddr::V6(v)=>v.is_loopback()||v.is_unspecified()||v.is_multicast()||v.is_unique_local()||v.is_unicast_link_local()
}}
const TTL:Duration=Duration::from_secs(30*24*3600);
#[derive(Serialize,Deserialize,Default)]struct CacheFile{entries:HashMap<String,CacheEntry>}
#[derive(Clone,Serialize,Deserialize)]struct CacheEntry{location:Location,at:u64}
pub struct GeoCache{path:PathBuf,entries:Mutex<HashMap<String,CacheEntry>>}
impl GeoCache{
 pub fn load(path:impl Into<PathBuf>)->Self{let path=path.into();let now=SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default().as_secs();let entries=std::fs::read(&path).ok().and_then(|b|serde_json::from_slice::<CacheFile>(&b).ok()).map(|f|f.entries.into_iter().filter(|(_,v)|now.saturating_sub(v.at)<TTL.as_secs()).collect()).unwrap_or_default();Self{path,entries:Mutex::new(entries)}}
 pub fn get(&self,lang:&str,ip:&str)->Option<Location>{let key=format!("{lang} {ip}");let now=SystemTime::now().duration_since(UNIX_EPOCH).ok()?.as_secs();self.entries.lock().ok()?.get(&key).filter(|v|now.saturating_sub(v.at)<TTL.as_secs()).map(|v|v.location.clone())}
 pub fn put(&self,lang:&str,ip:&str,location:Location){let at=SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default().as_secs();if let Ok(mut e)=self.entries.lock(){e.insert(format!("{lang} {ip}"),CacheEntry{location,at});}}
 pub fn save(&self)->Result<(),String>{let data=serde_json::to_vec(&CacheFile{entries:self.entries.lock().map_err(|e|e.to_string())?.clone()}).map_err(|e|e.to_string())?;if let Some(p)=self.path.parent(){std::fs::create_dir_all(p).map_err(|e|e.to_string())?;}let tmp=self.path.with_extension("tmp");std::fs::write(&tmp,data).map_err(|e|e.to_string())?;std::fs::rename(tmp,&self.path).map_err(|e|e.to_string())}
}
