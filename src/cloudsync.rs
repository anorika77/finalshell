use serde::{Deserialize,Serialize};
use serde_json::Value;
use std::collections::{BTreeMap,BTreeSet};

pub const PAYLOAD_SCHEMA:u32=1;
pub const ENVELOPE_FORMAT:u32=1;
const AAD:&[u8]=b"finallyshell-sync/1";
const ARGON_TIME:u32=3;
const ARGON_MEMORY:u32=64*1024;
const ARGON_LANES:u32=4;

#[derive(Debug,Clone,Default,Serialize,Deserialize,PartialEq)]
#[serde(rename_all="camelCase")]
pub struct Payload{pub schema:u32,#[serde(default,skip_serializing_if="String::is_empty")]pub device:String,#[serde(default,skip_serializing_if="Option::is_none")]pub updated_at:Option<String>,#[serde(default)]pub folders:Vec<Value>,#[serde(default)]pub hosts:Vec<Value>,#[serde(default)]pub settings:BTreeMap<String,Value>,#[serde(default,skip_serializing_if="BTreeMap::is_empty")]pub secrets:BTreeMap<String,String>}
#[derive(Debug,Clone,PartialEq,Eq)]
pub struct MergeReport{pub conflicts:usize}
impl Default for MergeReport{fn default()->Self{Self{conflicts:0}}}
fn id(v:&Value)->Option<&str>{v.get("id")?.as_str()}
fn map_items(items:&[Value])->BTreeMap<String,Value>{let mut m=BTreeMap::new();for v in items{if let Some(k)=id(v){m.entry(k.to_owned()).or_insert_with(||v.clone());}}m}
fn merge_map<T:Clone+PartialEq>(base:&BTreeMap<String,T>,local:&BTreeMap<String,T>,remote:&BTreeMap<String,T>,conflicts:&mut usize)->BTreeMap<String,T>{
 let keys:BTreeSet<_>=base.keys().chain(local.keys()).chain(remote.keys()).cloned().collect();let mut out=BTreeMap::new();
 for k in keys{let b=base.get(&k);let l=local.get(&k);let r=remote.get(&k);let chosen=match(l,r){
 (Some(l),Some(r)) if l==r=>Some(l),(Some(l),Some(r))=>{if b==Some(l){Some(r)}else if b==Some(r){Some(l)}else{if b.is_some(){*conflicts+=1;}Some(l)}},
 (Some(l),None)=>if b==Some(l){None}else{Some(l)},(None,Some(r))=>if b==Some(r){None}else{Some(r)},(None,None)=>None};
 if let Some(v)=chosen{out.insert(k,v.clone());}}
 out
}
fn merge_items(base:&[Value],local:&[Value],remote:&[Value],conflicts:&mut usize)->Vec<Value>{
 let b=map_items(base);let l=map_items(local);let r=map_items(remote);let merged=merge_map(&b,&l,&r,conflicts);
 let mut out=Vec::new();let mut seen=BTreeSet::new();
 for v in local{if let Some(k)=id(v){if seen.insert(k.to_owned()){if let Some(m)=merged.get(k){out.push(m.clone());}}}else{out.push(v.clone());}}
 for v in remote{if let Some(k)=id(v){if seen.insert(k.to_owned()){if let Some(m)=merged.get(k){out.push(m.clone());}}}}
 out
}
pub fn merge(base:Option<&Payload>,local:&Payload,remote:&Payload)->(Payload,MergeReport){
 let empty=Payload::default();let b=base.unwrap_or(&empty);let mut conflicts=0;
 let folders=merge_items(&b.folders,&local.folders,&remote.folders,&mut conflicts);
 let hosts=merge_items(&b.hosts,&local.hosts,&remote.hosts,&mut conflicts);
 let settings=merge_map(&b.settings,&local.settings,&remote.settings,&mut conflicts);
 let secrets=merge_map(&b.secrets,&local.secrets,&remote.secrets,&mut conflicts);
 (Payload{schema:PAYLOAD_SCHEMA,device:local.device.clone(),updated_at:local.updated_at.clone(),folders,hosts,settings,secrets},MergeReport{conflicts})
}
pub fn equivalent(a:&Payload,b:&Payload)->bool{
 let canon=|v:&Value|serde_json::to_string(v).unwrap_or_default();
 let mut ai:Vec<_>=a.folders.iter().map(canon).collect();let mut bi:Vec<_>=b.folders.iter().map(canon).collect();ai.sort();bi.sort();
 let mut ah:Vec<_>=a.hosts.iter().map(canon).collect();let mut bh:Vec<_>=b.hosts.iter().map(canon).collect();ah.sort();bh.sort();
 ai==bi&&ah==bh&&a.settings==b.settings&&a.secrets==b.secrets
}

#[derive(Debug,Clone,Serialize,Deserialize)]
struct Envelope {
 app:String, format:u32, kdf:String,
 #[serde(with="base64_bytes")] salt:Vec<u8>,
 t:u32,m:u32,p:u8,cipher:String,
 #[serde(with="base64_bytes")] nonce:Vec<u8>,
 #[serde(with="base64_bytes")] data:Vec<u8>,
}
mod base64_bytes {
 use base64::{engine::general_purpose::STANDARD,Engine};
 use serde::{Deserialize,Deserializer,Serializer};
 pub fn serialize<S:Serializer>(v:&Vec<u8>,s:S)->Result<S::Ok,S::Error>{s.serialize_str(&STANDARD.encode(v))}
 pub fn deserialize<'de,D:Deserializer<'de>>(d:D)->Result<Vec<u8>,D::Error>{let s=String::deserialize(d)?;STANDARD.decode(s).map_err(serde::de::Error::custom)}
}
#[derive(Debug,Clone,PartialEq,Eq)]
pub enum CryptoError { NotEnvelope,NewerFormat,WrongPassword,InvalidParameters,Internal(String) }
impl std::fmt::Display for CryptoError {fn fmt(&self,f:&mut std::fmt::Formatter<'_>)->std::fmt::Result{match self{Self::NotEnvelope=>f.write_str("remote file is not a FinalShell sync envelope"),Self::NewerFormat=>f.write_str("remote file was written by a newer version"),Self::WrongPassword=>f.write_str("wrong sync password"),Self::InvalidParameters=>f.write_str("invalid key-derivation parameters"),Self::Internal(e)=>write!(f,"cloud sync encryption: {e}")}}}
impl std::error::Error for CryptoError {}
fn valid_envelope(e:&Envelope)->bool{e.salt.len()>=8&&e.salt.len()<=64&&e.t>=1&&e.t<=10&&e.m>=8192&&e.m<=1024*1024&&e.p>=1&&e.p<=16&&e.nonce.len()==12}
fn derive(password:&str,e:&Envelope)->Result<[u8;32],CryptoError>{
 use argon2::{Algorithm,Argon2,Params,Version};
 let params=Params::new(e.m,e.t,e.p as u32,Some(32)).map_err(|x|CryptoError::Internal(x.to_string()))?;
 let a=Argon2::new(Algorithm::Argon2id,Version::V0x13,params);
 let mut key=[0u8;32];a.hash_password_into(password.as_bytes(),&e.salt,&mut key).map_err(|x|CryptoError::Internal(x.to_string()))?;Ok(key)
}
pub fn seal(password:&str,plaintext:&[u8],previous:Option<&[u8]>)->Result<Vec<u8>,CryptoError>{
 use aes_gcm::{Aes256Gcm, aead::{Aead,KeyInit},Nonce};
 use rand::{rngs::OsRng,RngCore};
 let old=previous.and_then(|b|serde_json::from_slice::<Envelope>(b).ok()).filter(valid_envelope);
 let mut salt=vec![0u8;16];let (t,m,p)=if let Some(e)=old.as_ref(){salt=e.salt.clone();(e.t,e.m,e.p)}else{OsRng.fill_bytes(&mut salt);(ARGON_TIME,ARGON_MEMORY,ARGON_LANES as u8)};
 let mut e=Envelope{app:"finallyshell".into(),format:ENVELOPE_FORMAT,kdf:"argon2id".into(),salt,t,m,p,cipher:"aes-256-gcm".into(),nonce:vec![0;12],data:Vec::new()};
 OsRng.fill_bytes(&mut e.nonce);
 let key=derive(password,&e)?;
 let cipher=Aes256Gcm::new_from_slice(&key).map_err(|x|CryptoError::Internal(x.to_string()))?;
 e.data=cipher.encrypt(Nonce::from_slice(&e.nonce),aes_gcm::aead::Payload{msg:plaintext,aad:AAD}).map_err(|x|CryptoError::Internal(x.to_string()))?;
 serde_json::to_vec_pretty(&e).map_err(|x|CryptoError::Internal(x.to_string()))
}
pub fn open(password:&str,data:&[u8])->Result<Vec<u8>,CryptoError>{
 use aes_gcm::{Aes256Gcm,aead::{Aead,KeyInit},Nonce};
 let e:Envelope=serde_json::from_slice(data).map_err(|_|CryptoError::NotEnvelope)?;
 if e.app!="finallyshell"||e.format==0{return Err(CryptoError::NotEnvelope)}
 if e.format>ENVELOPE_FORMAT{return Err(CryptoError::NewerFormat)}
 if e.kdf!="argon2id"||e.cipher!="aes-256-gcm"||!valid_envelope(&e){return Err(CryptoError::NotEnvelope)}
 let key=derive(password,&e)?;let cipher=Aes256Gcm::new_from_slice(&key).map_err(|x|CryptoError::Internal(x.to_string()))?;
 cipher.decrypt(Nonce::from_slice(&e.nonce),aes_gcm::aead::Payload{msg:&e.data,aad:AAD}).map_err(|_|CryptoError::WrongPassword)
}
