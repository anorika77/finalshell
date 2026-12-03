//! SSH private-key lifecycle and credential-backed authentication.
use crate::{keystore::{KeyStore,Secret,SecretBackend,KeyStoreError},ssh::SshCredentials};
use russh::keys::{self,ssh_key::{Algorithm,LineEnding,PrivateKey}};
use serde::{Deserialize,Serialize};
use std::sync::Arc;
#[derive(Debug,Clone,Serialize,Deserialize,PartialEq,Eq)]
pub struct KeyMetadata{pub id:String,pub label:String,pub algorithm:String,pub fingerprint:String,pub public_key:String}
#[derive(Debug)]
pub enum KeyManagerError{Store(KeyStoreError),InvalidKey(String),InvalidId,Index(String),Encoding(String)}
impl std::fmt::Display for KeyManagerError{fn fmt(&self,f:&mut std::fmt::Formatter<'_>)->std::fmt::Result{match self{Self::Store(e)=>write!(f,"{e}"),Self::InvalidKey(e)=>write!(f,"invalid SSH private key: {e}"),Self::InvalidId=>f.write_str("invalid SSH key identifier"),Self::Index(e)=>write!(f,"SSH key index: {e}"),Self::Encoding(e)=>write!(f,"SSH key encoding: {e}")}}}
impl std::error::Error for KeyManagerError{}
impl From<KeyStoreError> for KeyManagerError{fn from(e:KeyStoreError)->Self{Self::Store(e)}}
pub struct KeyManager<B:SecretBackend>{store:Arc<KeyStore<B>>}
impl<B:SecretBackend> Clone for KeyManager<B>{fn clone(&self)->Self{Self{store:self.store.clone()}}}
impl<B:SecretBackend> KeyManager<B>{
 pub fn new(backend:B)->Self{Self{store:Arc::new(KeyStore::new(backend))}}
 fn valid_id(id:&str)->bool{!id.is_empty()&&id!="index"&&id.len()<=128&&id.bytes().all(|b|b.is_ascii_alphanumeric()||b==b'-'||b==b'_'||b==b'.')}
 fn read_index(&self)->Result<Vec<KeyMetadata>,KeyManagerError>{
  match self.store.get("index"){Ok(mut secret)=>{let parsed=serde_json::from_slice(&secret.key).map_err(|e|KeyManagerError::Index(e.to_string()));secret.wipe();parsed},Err(KeyStoreError::NotFound)=>Ok(Vec::new()),Err(e)=>Err(e.into())}
 }
 fn write_index(&self,items:&[KeyMetadata])->Result<(),KeyManagerError>{
  let bytes=serde_json::to_vec(items).map_err(|e|KeyManagerError::Index(e.to_string()))?;
  self.store.put("index",&Secret{key:bytes,passphrase:String::new()})?;Ok(())
 }
 fn inspect(id:&str,label:&str,bytes:&[u8],passphrase:Option<&str>)->Result<KeyMetadata,KeyManagerError>{
  let pem=std::str::from_utf8(bytes).map_err(|e|KeyManagerError::InvalidKey(e.to_string()))?;
  let key=keys::decode_secret_key(pem,passphrase).map_err(|e|KeyManagerError::InvalidKey(e.to_string()))?;
  let public=key.public_key().to_openssh().map_err(|e|KeyManagerError::Encoding(e.to_string()))?;
  Ok(KeyMetadata{id:id.into(),label:label.into(),algorithm:key.algorithm().to_string(),fingerprint:key.fingerprint(Default::default()).to_string(),public_key:public})
 }
 pub fn import(&self,id:&str,label:&str,data:&[u8],passphrase:Option<&str>)->Result<KeyMetadata,KeyManagerError>{
  if !Self::valid_id(id){return Err(KeyManagerError::InvalidId)}
  let metadata=Self::inspect(id,label,data,passphrase)?;
  let mut items=self.read_index()?;items.retain(|x|x.id!=id);items.push(metadata.clone());items.sort_by(|a,b|a.label.to_lowercase().cmp(&b.label.to_lowercase()).then(a.id.cmp(&b.id)));
  self.store.put(id,&Secret{key:data.to_vec(),passphrase:passphrase.unwrap_or_default().into()})?;self.write_index(&items)?;Ok(metadata)
 }
 pub fn generate_ed25519(&self,id:&str,label:&str)->Result<(KeyMetadata,Vec<u8>),KeyManagerError>{
  if !Self::valid_id(id){return Err(KeyManagerError::InvalidId)}
  let mut rng=russh::keys::ssh_key::rand_core::OsRng;
  let key=PrivateKey::random(&mut rng,Algorithm::Ed25519).map_err(|e|KeyManagerError::InvalidKey(e.to_string()))?;
  let pem=key.to_openssh(LineEnding::LF).map_err(|e|KeyManagerError::Encoding(e.to_string()))?;
  let bytes=pem.as_bytes().to_vec();let metadata=self.import(id,label,&bytes,None)?;Ok((metadata,bytes))
 }
 pub fn list(&self)->Result<Vec<KeyMetadata>,KeyManagerError>{self.read_index()}
 pub fn export(&self,id:&str)->Result<Vec<u8>,KeyManagerError>{if !Self::valid_id(id){return Err(KeyManagerError::InvalidId)}Ok(self.store.get(id)?.key)}
 pub fn delete(&self,id:&str)->Result<(),KeyManagerError>{if !Self::valid_id(id){return Err(KeyManagerError::InvalidId)}self.store.delete(id)?;let mut items=self.read_index()?;items.retain(|x|x.id!=id);self.write_index(&items)}
 pub fn credentials(&self,id:&str)->Result<SshCredentials,KeyManagerError>{
  if !Self::valid_id(id){return Err(KeyManagerError::InvalidId)}
  let mut secret=self.store.get(id)?;
  let credentials=SshCredentials::PrivateKeyData{data:secret.key.clone(),passphrase:if secret.passphrase.is_empty(){None}else{Some(secret.passphrase.clone())}};
  secret.wipe();Ok(credentials)
 }
}
