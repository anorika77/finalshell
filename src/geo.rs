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


/// Online IP geolocation client. It batches requests to ip-api.com and
/// falls back to ip.sb when the batch service reports its rate limit.
pub struct OnlineGeo {
    client: reqwest::Client,
    api_url: String,
    fallback_url: String,
    api_next: tokio::sync::Mutex<std::time::Instant>,
    fallback_next: tokio::sync::Mutex<std::time::Instant>,
}
#[derive(Debug)]
pub enum GeoError { Http(String), Decode(String), Io(String), Checksum, InvalidData }
impl std::fmt::Display for GeoError {
 fn fmt(&self,f:&mut std::fmt::Formatter<'_>)->std::fmt::Result { match self {
  Self::Http(e)=>write!(f,"geolocation request: {e}"),Self::Decode(e)=>write!(f,"geolocation response: {e}"),
  Self::Io(e)=>write!(f,"geolocation data file: {e}"),Self::Checksum=>f.write_str("geolocation database checksum mismatch"),
  Self::InvalidData=>f.write_str("invalid geolocation database response")
 }}
}
impl std::error::Error for GeoError {}
#[derive(serde::Deserialize)]
struct ApiAnswer { status:Option<String>, country:Option<String>, #[serde(rename="regionName")] region:Option<String>, city:Option<String>, isp:Option<String>, query:Option<String> }
#[derive(serde::Deserialize)]
struct SbAnswer { country:Option<String>, region:Option<String>, city:Option<String>, isp:Option<String>, organization:Option<String> }
impl OnlineGeo {
 pub fn new()->Result<Self,GeoError>{
  let client=reqwest::Client::builder().user_agent("finallyshell").timeout(Duration::from_secs(30)).build().map_err(|e|GeoError::Http(e.to_string()))?;
  Ok(Self{client,api_url:"http://ip-api.com/batch".into(),fallback_url:"https://api.ip.sb/geoip/".into(),api_next:tokio::sync::Mutex::new(std::time::Instant::now()),fallback_next:tokio::sync::Mutex::new(std::time::Instant::now())})
 }
 pub fn with_endpoints(mut self,api:&str,fallback:&str)->Self{self.api_url=api.into();self.fallback_url=fallback.into();self}
 async fn wait(slot:&tokio::sync::Mutex<std::time::Instant>)->Result<(),GeoError>{
  let mut next=slot.lock().await;let now=std::time::Instant::now();if *next>now{tokio::time::sleep(*next-now).await;}Ok(())
 }
 async fn hold(slot:&tokio::sync::Mutex<std::time::Instant>,delay:Duration){let mut next=slot.lock().await;let candidate=std::time::Instant::now()+delay;if candidate>*next{*next=candidate;}}
 pub async fn lookup(&self,ips:&[String],language:&str)->Result<HashMap<String,Location>,GeoError>{
  let mut result=HashMap::new();
  for batch in ips.chunks(100){
   Self::wait(&self.api_next).await?;
   let lang=if language=="zh-Hans"||language=="zh-CN"||language=="zh"{"zh-CN"}else{"en"};
   let response=self.client.post(&self.api_url).query(&[("fields","status,message,country,regionName,city,isp,query"),("lang",lang)]).json(batch).send().await.map_err(|e|GeoError::Http(e.to_string()))?;
   let ttl=response.headers().get("X-Ttl").and_then(|v|v.to_str().ok()).and_then(|v|v.parse::<u64>().ok()).filter(|v|*v>0).unwrap_or(60);
   let remaining=response.headers().get("X-Rl").and_then(|v|v.to_str().ok()).and_then(|v|v.parse::<u32>().ok());
   if remaining==Some(0)||response.status()==reqwest::StatusCode::TOO_MANY_REQUESTS{
    Self::hold(&self.api_next,Duration::from_secs(ttl)).await;
    let fallback=self.lookup_fallback(batch).await?;result.extend(fallback);continue;
   }
   if !response.status().is_success(){return Err(GeoError::Http(format!("ip-api.com returned {}",response.status())));}
   let answers:Vec<ApiAnswer>=response.json().await.map_err(|e|GeoError::Decode(e.to_string()))?;
   for a in answers{if let Some(ip)=a.query{let loc=if a.status.as_deref()==Some("success"){Location{country:a.country.unwrap_or_default(),region:a.region.unwrap_or_default(),city:a.city.unwrap_or_default(),isp:a.isp.unwrap_or_default()}}else{Location::default()};result.insert(ip,loc);}}
  }
  Ok(result)
 }
 async fn lookup_fallback(&self,ips:&[String])->Result<HashMap<String,Location>,GeoError>{
  let mut out=HashMap::new();
  for ip in ips{
   Self::wait(&self.fallback_next).await?;Self::hold(&self.fallback_next,Duration::from_millis(650)).await;
   let mut url=reqwest::Url::parse(&self.fallback_url).map_err(|e|GeoError::Http(e.to_string()))?;
   url.path_segments_mut().map_err(|_|GeoError::Http("invalid fallback URL".into()))?.pop_if_empty().push(ip);
   let response=self.client.get(url).send().await.map_err(|e|GeoError::Http(e.to_string()))?;
   if response.status()==reqwest::StatusCode::TOO_MANY_REQUESTS{return Err(GeoError::Http("ip.sb rate limit reached".into()));}
   if response.status()==reqwest::StatusCode::BAD_REQUEST||response.status()==reqwest::StatusCode::NOT_FOUND{out.insert(ip.clone(),Location::default());continue;}
   if !response.status().is_success(){return Err(GeoError::Http(format!("ip.sb returned {}",response.status())));}
   let a:SbAnswer=response.json().await.map_err(|e|GeoError::Decode(e.to_string()))?;
   out.insert(ip.clone(),Location{country:a.country.unwrap_or_default(),region:a.region.unwrap_or_default(),city:a.city.unwrap_or_default(),isp:a.isp.or(a.organization).unwrap_or_default()});
  }
  Ok(out)
 }
}

#[derive(Debug,Clone)]
pub struct GeoDatabaseFile { pub name:&'static str,pub size:usize,pub sha256:&'static str,pub urls:&'static [&'static str] }
pub const GEO_V4:GeoDatabaseFile=GeoDatabaseFile{name:"ip2region_v4.xdb",size:11_122_036,sha256:"8e31bbdccb5bf21028af10592d4312ec975da0bffa108c0c5d862a12190f9ad3",urls:&["https://raw.githubusercontent.com/lionsoul2014/ip2region/v3.18.0/data/ip2region_v4.xdb","https://cdn.jsdelivr.net/gh/lionsoul2014/ip2region@v3.18.0/data/ip2region_v4.xdb"]};
pub const GEO_V6:GeoDatabaseFile=GeoDatabaseFile{name:"ip2region_v6.xdb",size:37_277_813,sha256:"939f6b46bd2b8bec3cf7c5ceb8ba782266ae9b1f35b5ba7916700dec0b7506ed",urls:&["https://raw.githubusercontent.com/lionsoul2014/ip2region/v3.18.0/data/ip2region_v6.xdb"]};
/// Downloads a pinned ip2region release, checks exact size and SHA-256,
/// and atomically installs only a verified database.
pub async fn download_database(client:&reqwest::Client,file:&GeoDatabaseFile,directory:&Path)->Result<PathBuf,GeoError>{
 use sha2::{Digest,Sha256};
 tokio::fs::create_dir_all(directory).await.map_err(|e|GeoError::Io(e.to_string()))?;
 let mut failures=Vec::new();
 for source in file.urls{
  let response=match client.get(*source).header(reqwest::header::USER_AGENT,"finallyshell").timeout(Duration::from_secs(180)).send().await{Ok(v)=>v,Err(e)=>{failures.push(e.to_string());continue;}};
  if !response.status().is_success(){failures.push(format!("{}: {}",source,response.status()));continue;}
  let bytes=match response.bytes().await{Ok(v)=>v,Err(e)=>{failures.push(e.to_string());continue;}};
  if bytes.len()!=file.size{failures.push(format!("{}: unexpected size {}",source,bytes.len()));continue;}
  let digest=format!("{:x}",Sha256::digest(&bytes));
  if !digest.eq_ignore_ascii_case(file.sha256){failures.push(format!("{}: checksum mismatch",source));continue;}
  let target=directory.join(file.name);let temp=directory.join(format!(".{}.part",file.name));
  tokio::fs::write(&temp,&bytes).await.map_err(|e|GeoError::Io(e.to_string()))?;
  if let Err(e)=tokio::fs::rename(&temp,&target).await{let _=tokio::fs::remove_file(&temp).await;return Err(GeoError::Io(e.to_string()));}
  return Ok(target);
 }
 Err(GeoError::Http(failures.join("; ")))
}
