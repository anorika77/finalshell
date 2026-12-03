use serde::{Deserialize,Serialize};
use sha2::{Digest,Sha256};
use std::sync::atomic::{AtomicU64,Ordering};
use base64::{engine::general_purpose::STANDARD,Engine};

pub const CHUNK_SIZE:usize=2048;
const MAX_PARTS:usize=64;
static GENERATION:AtomicU64=AtomicU64::new(1);
pub trait SecretBackend:Send+Sync {fn get(&self,key:&str)->Result<Option<String>,String>;fn set(&self,key:&str,value:&str)->Result<(),String>;fn delete(&self,key:&str)->Result<(),String>;}
#[derive(Debug,Clone,Serialize,Deserialize,Default)]
pub struct Secret { #[serde(with="base64_key")] pub key:Vec<u8>, #[serde(default,skip_serializing_if="String::is_empty")] pub passphrase:String }
mod base64_key {use super::*;use serde::{Deserializer,Serializer};pub fn serialize<S:Serializer>(v:&Vec<u8>,s:S)->Result<S::Ok,S::Error>{s.serialize_str(&STANDARD.encode(v))}pub fn deserialize<'de,D:Deserializer<'de>>(d:D)->Result<Vec<u8>,D::Error>{let s=String::deserialize(d)?;STANDARD.decode(s).map_err(serde::de::Error::custom)}}
impl Secret {pub fn wipe(&mut self){self.key.fill(0);self.key.clear();self.passphrase.clear();}}
#[derive(Debug,Clone,PartialEq,Eq)]pub enum KeyStoreError{Backend(String),NotFound,Incomplete,TooLarge}
impl std::fmt::Display for KeyStoreError{fn fmt(&self,f:&mut std::fmt::Formatter<'_>)->std::fmt::Result{match self{Self::Backend(e)=>write!(f,"credential store: {e}"),Self::NotFound=>f.write_str("key is not in the credential store"),Self::Incomplete=>f.write_str("key in credential store is incomplete"),Self::TooLarge=>f.write_str("key is too large")}}}
impl std::error::Error for KeyStoreError{}
#[derive(Clone)]struct Manifest{generation:String,parts:usize,digest:String}
pub struct KeyStore<B:SecretBackend>{backend:B}
impl<B:SecretBackend> KeyStore<B>{
 pub fn new(backend:B)->Self{Self{backend}}
 fn manifest_key(id:&str)->String{format!("sshkey/{id}")}
 fn part_key(id:&str,g:&str,n:usize)->String{format!("sshkey/{id}/{g}/{n}")}
 fn read_manifest(&self,id:&str)->Result<Option<Manifest>,KeyStoreError>{let Some(s)=self.backend.get(&Self::manifest_key(id)).map_err(KeyStoreError::Backend)? else{return Ok(None)};let f:Vec<_>=s.split_whitespace().collect();if f.len()!=4||f[0]!="v1"{return Ok(None)}let Ok(parts)=f[2].parse::<usize>() else{return Ok(None)};if parts==0||parts>MAX_PARTS||f[1].is_empty()||f[3].len()!=64{return Ok(None)}Ok(Some(Manifest{generation:f[1].into(),parts,digest:f[3].into()}))}
 pub fn put(&self,id:&str,secret:&Secret)->Result<(),KeyStoreError>{let payload=serde_json::to_vec(secret).map_err(|e|KeyStoreError::Backend(e.to_string()))?;let mut chunks:Vec<&[u8]>=Vec::new();let mut at=0usize;while at<payload.len(){let mut end=(at+CHUNK_SIZE).min(payload.len());while end>at&&!std::str::from_utf8(&payload[at..end]).is_ok(){end-=1;}if end==at{return Err(KeyStoreError::Incomplete)}chunks.push(&payload[at..end]);at=end;}let parts=chunks.len();if parts==0||parts>MAX_PARTS{return Err(KeyStoreError::TooLarge)}let old=self.read_manifest(id)?;let generation=format!("{:x}-{:x}",std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap_or_default().as_nanos(),GENERATION.fetch_add(1,Ordering::Relaxed));let digest=format!("{:x}",Sha256::digest(&payload));for(n,chunk)in chunks.iter().enumerate(){let value=std::str::from_utf8(chunk).map_err(|_|KeyStoreError::Incomplete)?;if let Err(e)=self.backend.set(&Self::part_key(id,&generation,n),value){for i in 0..n{let _=self.backend.delete(&Self::part_key(id,&generation,i));}return Err(KeyStoreError::Backend(e))}}let line=format!("v1 {generation} {parts} {digest}");if let Err(e)=self.backend.set(&Self::manifest_key(id),&line){for i in 0..parts{let _=self.backend.delete(&Self::part_key(id,&generation,i));}return Err(KeyStoreError::Backend(e))}if let Some(old)=old{for i in 0..old.parts{let _=self.backend.delete(&Self::part_key(id,&old.generation,i));}}Ok(())}
 pub fn get(&self,id:&str)->Result<Secret,KeyStoreError>{let m=self.read_manifest(id)?.ok_or(KeyStoreError::NotFound)?;let mut payload=Vec::new();for i in 0..m.parts{let v=self.backend.get(&Self::part_key(id,&m.generation,i)).map_err(KeyStoreError::Backend)?.ok_or(KeyStoreError::Incomplete)?;if v.len()>CHUNK_SIZE{return Err(KeyStoreError::Incomplete)}payload.extend_from_slice(v.as_bytes());}if format!("{:x}",Sha256::digest(&payload))!=m.digest{return Err(KeyStoreError::Incomplete)}serde_json::from_slice(&payload).map_err(|_|KeyStoreError::Incomplete)}
 pub fn backend_get(&self,key:&str)->Result<Option<String>,KeyStoreError>{self.backend.get(key).map_err(KeyStoreError::Backend)}
 pub fn backend_set(&self,key:&str,value:&str)->Result<(),KeyStoreError>{self.backend.set(key,value).map_err(KeyStoreError::Backend)}
 pub fn delete(&self,id:&str)->Result<(),KeyStoreError>{let m=self.read_manifest(id)?;self.backend.delete(&Self::manifest_key(id)).map_err(KeyStoreError::Backend)?;if let Some(m)=m{for i in 0..m.parts{self.backend.delete(&Self::part_key(id,&m.generation,i)).map_err(KeyStoreError::Backend)?;}}Ok(())}
}

/// Native platform credential-store adapter. Uses macOS Keychain,
/// Windows Credential Manager and Linux kernel keyutils according to the
/// target platform; no plaintext file fallback is provided.
#[derive(Debug,Clone,Copy,Default)]
pub struct PlatformSecretBackend;
impl PlatformSecretBackend {
 const SERVICE:&'static str="FinalShell";
 fn entry(key:&str)->Result<keyring::Entry,String>{
  keyring::Entry::new(Self::SERVICE,key).map_err(|e|e.to_string())
 }
}
impl SecretBackend for PlatformSecretBackend {
 fn get(&self,key:&str)->Result<Option<String>,String>{
  let entry=Self::entry(key)?;
  match entry.get_password(){Ok(v)=>Ok(Some(v)),Err(keyring::Error::NoEntry)=>Ok(None),Err(e)=>Err(e.to_string())}
 }
 fn set(&self,key:&str,value:&str)->Result<(),String>{
  Self::entry(key)?.set_password(value).map_err(|e|e.to_string())
 }
 fn delete(&self,key:&str)->Result<(),String>{
  match Self::entry(key)?.delete_credential(){Ok(())|Err(keyring::Error::NoEntry)=>Ok(()),Err(e)=>Err(e.to_string())}
 }
}
