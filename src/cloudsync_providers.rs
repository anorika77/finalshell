use crate::cloudsync::{Remote,RemoteError,Version};
use async_trait::async_trait;
use hmac::{Hmac,Mac};
use reqwest::{header::{HeaderMap,AUTHORIZATION,CONTENT_TYPE,ETAG},Method,StatusCode,Url};
use serde::Deserialize;
use sha2::{Digest,Sha256};
use std::{collections::BTreeMap,time::Duration};

const FILE_NAME:&str="finallyshell-sync.json";
const MAX_BODY:usize=16*1024*1024;

fn client()->Result<reqwest::Client,RemoteError>{
 reqwest::Client::builder().user_agent("finallyshell").timeout(Duration::from_secs(60)).build().map_err(|e|RemoteError::Http(e.to_string()))
}
fn classify(s:StatusCode)->RemoteError{
 match s{StatusCode::NOT_FOUND|StatusCode::GONE=>RemoteError::NotFound,StatusCode::UNAUTHORIZED|StatusCode::FORBIDDEN=>RemoteError::Auth,StatusCode::CONFLICT|StatusCode::PRECONDITION_FAILED=>RemoteError::Conflict,_=>RemoteError::Http(s.to_string())}
}
async fn body_limited(r:reqwest::Response)->Result<Vec<u8>,RemoteError>{
 let b=r.bytes().await.map_err(|e|RemoteError::Http(e.to_string()))?;
 if b.len()>MAX_BODY{return Err(RemoteError::Http("remote envelope exceeds 16 MiB".into()))}Ok(b.to_vec())
}
fn header_text(h:&HeaderMap,k:reqwest::header::HeaderName)->String{h.get(k).and_then(|v|v.to_str().ok()).unwrap_or("").to_owned()}

#[derive(Debug,Clone)]
pub struct GistRemote{
 pub token:String,pub id:String,pub base_url:String,pub client:reqwest::Client
}
impl GistRemote{
 pub fn new(token:impl Into<String>,id:impl Into<String>)->Result<Self,RemoteError>{
  Ok(Self{token:token.into(),id:id.into(),base_url:"https://api.github.com".into(),client:client()?})
 }
 pub fn with_base_url(mut self,url:impl Into<String>)->Self{self.base_url=url.into().trim_end_matches('/').to_owned();self}
 fn api(&self,path:&str)->String{format!("{}{}",self.base_url,path)}
 fn auth(&self,r:reqwest::RequestBuilder)->reqwest::RequestBuilder{r.bearer_auth(&self.token).header("Accept","application/vnd.github+json").header("X-GitHub-Api-Version","2022-11-28")}
 async fn fetch(&self,id:&str)->Result<GistDoc,RemoteError>{
  let r=self.auth(self.client.get(self.api(&format!("/gists/{}",id)))).send().await.map_err(|e|RemoteError::Http(e.to_string()))?;
  if !r.status().is_success(){return Err(classify(r.status()))}
  r.json().await.map_err(|e|RemoteError::Http(e.to_string()))
 }
 async fn find(&self)->Result<String,RemoteError>{
  let mut next=Some(self.api("/gists?per_page=100"));let mut best=None;
  for _ in 0..10{
   let Some(url)=next.take() else{break};
   let r=self.auth(self.client.get(&url)).send().await.map_err(|e|RemoteError::Http(e.to_string()))?;
   if !r.status().is_success(){return Err(classify(r.status()))}
   let link=r.headers().get(reqwest::header::LINK).and_then(|v|v.to_str().ok()).unwrap_or("").to_owned();
   let docs:Vec<GistDoc>=r.json().await.map_err(|e|RemoteError::Http(e.to_string()))?;
   for d in docs{if d.files.contains_key(FILE_NAME)&&!d.id.is_empty()&&best.is_none(){best=Some(d.id)}}
   next=link.split(',').find_map(|part|{
    let mut it=part.trim().split(';');let target=it.next()?.trim();
    let is_next=it.any(|x|x.trim().replace(' ',"")=="rel=\\"next\\"");
    if !is_next||!target.starts_with('<')||!target.ends_with('>'){return None}
    let candidate=&target[1..target.len()-1];
    let a=Url::parse(&self.base_url).ok()?;let b=Url::parse(candidate).ok()?;
    if a.scheme()!=b.scheme()||a.host_str()!=b.host_str(){None}else{Some(candidate.to_owned())}
   });
  }
  best.ok_or(RemoteError::NotFound)
 }
 async fn create(&self,data:&[u8])->Result<(String,Version),RemoteError>{
  let content=std::str::from_utf8(data).map_err(|_|RemoteError::Http("gist payload must be UTF-8".into()))?;
  let body=serde_json::json!({"description":"Finalshell sync (encrypted, do not edit)","public":false,"files":{FILE_NAME:{"content":content}}});
  let r=self.auth(self.client.post(self.api("/gists"))).json(&body).send().await.map_err(|e|RemoteError::Http(e.to_string()))?;
  if r.status()!=StatusCode::CREATED{return Err(classify(r.status()))}
  let d:GistDoc=r.json().await.map_err(|e|RemoteError::Http(e.to_string()))?;
  if d.id.is_empty(){return Err(RemoteError::Http("GitHub returned an empty gist ID".into()))}
  Ok((d.id,Version{tag:d.version()}))
 }
}
#[derive(Debug,Deserialize)]
struct GistDoc{#[serde(default)]id:String,#[serde(default)]updated_at:String,#[serde(default)]history:Vec<GistRevision>,#[serde(default)]files:BTreeMap<String,GistFile>}
#[derive(Debug,Deserialize)]
struct GistRevision{#[serde(default)]version:String}
#[derive(Debug,Deserialize)]
struct GistFile{#[serde(default)]content:String,#[serde(default)]truncated:bool,#[serde(default)]raw_url:String}
impl GistDoc{fn version(&self)->String{self.history.first().map(|x|x.version.clone()).filter(|x|!x.is_empty()).unwrap_or_else(||self.updated_at.clone())}}
#[async_trait]
impl Remote for GistRemote{
 async fn get(&self)->Result<(Vec<u8>,Version),RemoteError>{
  if self.token.is_empty(){return Err(RemoteError::Auth)}
  let id=if self.id.is_empty(){self.find().await?}else{self.id.clone()};
  let d=self.fetch(&id).await?;let f=d.files.get(FILE_NAME).ok_or(RemoteError::NotFound)?;
  let data=if f.truncated{
   let u=Url::parse(&f.raw_url).map_err(|_|RemoteError::InvalidUrl)?;
   if u.scheme()!="https"||!(u.host_str()==Some("githubusercontent.com")||u.host_str().map(|h|h.ends_with(".githubusercontent.com")).unwrap_or(false)){return Err(RemoteError::InvalidUrl)}
   let r=self.client.get(u).send().await.map_err(|e|RemoteError::Http(e.to_string()))?;
   if !r.status().is_success(){return Err(classify(r.status()))}body_limited(r).await?
  }else{f.content.as_bytes().to_vec()};
  Ok((data,Version{tag:format!("{}:{}",id,d.version())}))
 }
 async fn put(&self,data:&[u8],previous:Option<&Version>)->Result<Version,RemoteError>{
  if self.token.is_empty(){return Err(RemoteError::Auth)}
  let content=std::str::from_utf8(data).map_err(|_|RemoteError::Http("gist payload must be UTF-8".into()))?;
  let id=if self.id.is_empty(){String::new()}else{self.id.clone()};
  if id.is_empty(){let (new_id,v)=self.create(data).await?;return Ok(Version{tag:format!("{}:{}",new_id,v.tag)})}
  let current=self.fetch(&id).await?;
  if let Some(p)=previous{if !p.tag.is_empty()&&format!("{}:{}",id,current.version())!=p.tag{return Err(RemoteError::Conflict)}}
  else if current.files.contains_key(FILE_NAME){return Err(RemoteError::Conflict)}
  let body=serde_json::json!({"files":{FILE_NAME:{"content":content}}});
  let r=self.auth(self.client.patch(self.api(&format!("/gists/{}",id)))).json(&body).send().await.map_err(|e|RemoteError::Http(e.to_string()))?;
  if !r.status().is_success(){return Err(classify(r.status()))}
  let d:GistDoc=r.json().await.map_err(|e|RemoteError::Http(e.to_string()))?;
  Ok(Version{tag:format!("{}:{}",id,d.version())})
 }
}

#[derive(Debug,Clone)]
pub struct S3Remote{
 pub endpoint:String,pub region:String,pub bucket:String,pub key:String,
 pub access_key_id:String,pub secret_access_key:String,pub client:reqwest::Client
}
impl S3Remote{
 pub fn new(endpoint:impl Into<String>,bucket:impl Into<String>,access_key_id:impl Into<String>,secret_access_key:impl Into<String>)->Result<Self,RemoteError>{
  Ok(Self{endpoint:endpoint.into(),region:"us-east-1".into(),bucket:bucket.into(),key:FILE_NAME.into(),access_key_id:access_key_id.into(),secret_access_key:secret_access_key.into(),client:client()?})
 }
 pub fn region(mut self,v:impl Into<String>)->Self{self.region=v.into();self}
 pub fn key(mut self,v:impl Into<String>)->Self{self.key=v.into();self}
 fn object_url(&self)->Result<Url,RemoteError>{
  let mut ep=self.endpoint.trim().trim_end_matches('/').to_owned();
  if !ep.contains("://"){ep=format!("https://{ep}")}
  let mut u=Url::parse(&ep).map_err(|_|RemoteError::InvalidUrl)?;
  if !matches!(u.scheme(),"http"|"https")||u.host_str().is_none()||self.bucket.is_empty(){return Err(RemoteError::InvalidUrl)}
  let key=if self.key.is_empty(){FILE_NAME}else{self.key.trim_start_matches('/')};
  let path=format!("{}/{}/{}",u.path().trim_end_matches('/'),self.bucket,key);
  u.set_path(&path);u.set_query(None);u.set_fragment(None);Ok(u)
 }
 async fn request(&self,method:Method,data:Option<&[u8]>,prev:Option<&Version>)->Result<reqwest::Response,RemoteError>{
  if self.access_key_id.is_empty()||self.secret_access_key.is_empty(){return Err(RemoteError::Auth)}
  let u=self.object_url()?;let payload=data.unwrap_or(&[]);
  let payload_hash=hex(&Sha256::digest(payload));
  let now=chrono::Utc::now();let amz=now.format("%Y%m%dT%H%M%SZ").to_string();let day=now.format("%Y%m%d").to_string();
  let host=u.host_str().ok_or(RemoteError::InvalidUrl)?.to_owned();
  let host=if let Some(p)=u.port(){format!("{host}:{p}")}else{host};
  let path=aws_path(u.path());
  let mut headers=vec![("host",host.clone()),("x-amz-content-sha256",payload_hash.clone()),("x-amz-date",amz.clone())];
  if data.is_some(){headers.push(("content-type","application/json".into()))}
  if let Some(v)=prev{if !v.tag.is_empty(){headers.push(("if-match",v.tag.clone()))}}
  headers.sort_by(|a,b|a.0.cmp(b.0));
  let canonical_headers=headers.iter().map(|(k,v)|format!("{k}:{v.trim()}\n")).collect::<String>();
  let signed=headers.iter().map(|(k,_)|*k).collect::<Vec<_>>().join(";");
  let canonical=format!("{}\n{}\n\n{}\n{}\n{}",method,path,canonical_headers,signed,payload_hash);
  let scope=format!("{day}/{}/s3/aws4_request",self.region);
  let to_sign=format!("AWS4-HMAC-SHA256\n{amz}\n{scope}\n{}",hex(&Sha256::digest(canonical.as_bytes())));
  let kdate=hmac_sha256(format!("AWS4{}",self.secret_access_key).as_bytes(),day.as_bytes());
  let kregion=hmac_sha256(&kdate,self.region.as_bytes());let kservice=hmac_sha256(&kregion,b"s3");let signing=hmac_sha256(&kservice,b"aws4_request");
  let signature=hex(&hmac_sha256(&signing,to_sign.as_bytes()));
  let auth=format!("AWS4-HMAC-SHA256 Credential={}/{}, SignedHeaders={}, Signature={}",self.access_key_id,scope,signed,signature);
  let mut r=self.client.request(method,u).header("Host",host).header("x-amz-date",amz).header("x-amz-content-sha256",payload_hash).header(AUTHORIZATION,auth);
  if data.is_some(){r=r.header(CONTENT_TYPE,"application/json").body(payload.to_vec())}
  if let Some(v)=prev{if !v.tag.is_empty(){r=r.header("If-Match",&v.tag)}}
  r.send().await.map_err(|e|RemoteError::Http(e.to_string()))
 }
}
#[async_trait]
impl Remote for S3Remote{
 async fn get(&self)->Result<(Vec<u8>,Version),RemoteError>{
  let r=self.request(Method::GET,None,None).await?;if !r.status().is_success(){return Err(classify(r.status()))}
  let tag=header_text(r.headers(),ETAG);Ok((body_limited(r).await?,Version{tag}))
 }
 async fn put(&self,data:&[u8],previous:Option<&Version>)->Result<Version,RemoteError>{
  let r=self.request(Method::PUT,Some(data),previous).await?;let s=r.status();
  if s==StatusCode::NOT_IMPLEMENTED&&previous.and_then(|v|if v.tag.is_empty(){None}else{Some(v)}).is_some(){
   let r=self.request(Method::PUT,Some(data),None).await?;if !r.status().is_success(){return Err(classify(r.status()))}
   return Ok(Version{tag:header_text(r.headers(),ETAG)})
  }
  if !s.is_success(){return Err(classify(s))}
  Ok(Version{tag:header_text(r.headers(),ETAG)})
 }
}
fn hex(b:&[u8])->String{b.iter().map(|x|format!("{x:02x}")).collect()}
fn hmac_sha256(key:&[u8],data:&[u8])->Vec<u8>{let mut m=Hmac::<Sha256>::new_from_slice(key).expect("HMAC accepts arbitrary key length");m.update(data);m.finalize().into_bytes().to_vec()}
fn aws_escape(s:&str)->String{
 let mut out=String::new();for b in s.bytes(){if b.is_ascii_alphanumeric()||matches!(b,b'-'|b'_'|b'.'|b'~'){out.push(b as char)}else{out.push_str(&format!("%{b:02X}"))}}out
}
fn aws_path(path:&str)->String{
 let mut out=String::new();let b=path.as_bytes();let mut i=0;
 while i<b.len(){let c=b[i];if c==b'%'&&i+2<b.len()&&b[i+1].is_ascii_hexdigit()&&b[i+2].is_ascii_hexdigit(){out.push('%');out.push((b[i+1] as char).to_ascii_uppercase());out.push((b[i+2] as char).to_ascii_uppercase());i+=3;continue}
 if c==b'/'||c.is_ascii_alphanumeric()||matches!(c,b'-'|b'_'|b'.'|b'~'){out.push(c as char)}else{out.push_str(&format!("%{c:02X}"))}i+=1;}out
}
