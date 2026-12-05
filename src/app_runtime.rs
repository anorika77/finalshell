use std::{sync::Arc, time::{Duration, Instant}};

use async_trait::async_trait;
use tokio::sync::Mutex;

use crate::{
    cloudsync::{self, Payload, Remote, RemoteError, SyncRequest, SyncResult},
    cloudsync_providers::{GistRemote, S3Remote},
    cloudsync_settings::{CloudProviderConfig, CloudSyncSettings},
};

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum VaultError { Unavailable, Backend(String) }
impl std::fmt::Display for VaultError {
 fn fmt(&self,f:&mut std::fmt::Formatter<'_>)->std::fmt::Result {
  match self {Self::Unavailable=>f.write_str("credential store unavailable"),Self::Backend(e)=>f.write_str(e)}
 }
}
impl std::error::Error for VaultError {}

#[async_trait]
pub trait SecretVault: Send+Sync+'static {
 async fn get(&self,key:&str)->Result<Option<String>,VaultError>;
 async fn set(&self,key:&str,value:&str)->Result<(),VaultError>;
 async fn delete(&self,key:&str)->Result<(),VaultError>;
}

/// Serializes credential-store access. A read queued after a write observes
/// that write, and a slow native keychain prompt never blocks the UI thread.
pub struct QueuedSecretVault<V:SecretVault> { backend:Arc<V>, gate:Mutex<()> }
impl<V:SecretVault> QueuedSecretVault<V> {
 pub fn new(backend:Arc<V>)->Self {Self{backend,gate:Mutex::new(())}}
 pub async fn get(&self,key:&str)->Result<Option<String>,VaultError>{
  let _guard=self.gate.lock().await;self.backend.get(key).await
 }
 pub async fn set(&self,key:&str,value:&str)->Result<(),VaultError>{
  let _guard=self.gate.lock().await;self.backend.set(key,value).await
 }
 pub async fn delete(&self,key:&str)->Result<(),VaultError>{
  let _guard=self.gate.lock().await;self.backend.delete(key).await
 }
}

#[derive(Debug,Clone,PartialEq,Eq)]
pub enum SyncRuntimeError { Disabled, MissingSetting(&'static str), Secret(VaultError), Remote(RemoteError) }
impl std::fmt::Display for SyncRuntimeError {
 fn fmt(&self,f:&mut std::fmt::Formatter<'_>)->std::fmt::Result {
  match self {Self::Disabled=>f.write_str("cloud sync is disabled"),Self::MissingSetting(s)=>write!(f,"cloud sync setting is missing: {s}"),Self::Secret(e)=>write!(f,"cloud sync credential: {e}"),Self::Remote(e)=>write!(f,"{e}")}
 }
}
impl std::error::Error for SyncRuntimeError {}
impl From<VaultError> for SyncRuntimeError {fn from(e:VaultError)->Self{Self::Secret(e)}}
impl From<RemoteError> for SyncRuntimeError {fn from(e:RemoteError)->Self{Self::Remote(e)}}

#[derive(Debug,Clone)]
pub struct SyncRuntimeRequest {
 pub settings:CloudSyncSettings,
 pub sync_password_secret:String,
 pub local:Payload,
 pub base:Option<Vec<u8>>,
 pub include_secrets:bool,
 pub base_includes_secrets:bool,
 pub force_replace_remote:bool,
}

#[derive(Debug,Clone,Default)]
pub struct SyncRuntimeState {
 pub running:bool,
 pub last_attempt:Option<Instant>,
 pub next_check:Option<Instant>,
 pub last_success_unix:Option<u64>,
 pub last_error:Option<String>,
 pub last_result:Option<SyncResultSummary>,
}
#[derive(Debug,Clone,PartialEq,Eq)]
pub struct SyncResultSummary {
 pub uploaded:bool,pub created:bool,pub changed:bool,pub conflicts:usize,pub remote_device:String
}

pub struct SyncCoordinator<V:SecretVault> { vault:Arc<QueuedSecretVault<V>> }
impl<V:SecretVault> SyncCoordinator<V> {
 pub fn new(vault:Arc<QueuedSecretVault<V>>)->Self {Self{vault}}
 async fn secret(&self,key:&str)->Result<String,SyncRuntimeError>{
  self.vault.get(key).await?.filter(|v|!v.is_empty()).ok_or(SyncRuntimeError::MissingSetting("credential"))
 }
 async fn build_remote(&self,cfg:&CloudProviderConfig)->Result<Box<dyn Remote>,SyncRuntimeError>{
  match cfg {
   CloudProviderConfig::Disabled=>Err(SyncRuntimeError::Disabled),
   CloudProviderConfig::WebDav{url,username_secret,password_secret}=>{
    if url.trim().is_empty(){return Err(SyncRuntimeError::MissingSetting("WebDAV URL"))}
    let username=match username_secret {Some(k)=>self.vault.get(k).await?.unwrap_or_default(),None=>String::new()};
    let password=match password_secret {Some(k)=>self.vault.get(k).await?.unwrap_or_default(),None=>String::new()};
    Ok(Box::new(cloudsync::WebDavRemote::new(url.clone(),username,password)?))
   }
   CloudProviderConfig::GitHubGist{gist_id,token_secret,api_base_url}=>{
    let token=self.secret(token_secret).await?;
    let remote=GistRemote::new(token,gist_id.clone().unwrap_or_default())?;
    Ok(Box::new(match api_base_url {Some(url) if !url.trim().is_empty()=>remote.with_base_url(url.clone()),_=>remote}))
   }
   CloudProviderConfig::S3{endpoint,region,bucket,object_key,access_key_secret,secret_key_secret}=>{
    if endpoint.trim().is_empty(){return Err(SyncRuntimeError::MissingSetting("S3 endpoint"))}
    if bucket.trim().is_empty(){return Err(SyncRuntimeError::MissingSetting("S3 bucket"))}
    let access=self.secret(access_key_secret).await?;
    let secret=self.secret(secret_key_secret).await?;
    let mut remote=S3Remote::new(endpoint.clone(),bucket.clone(),access,secret)?;
    if !region.trim().is_empty(){remote=remote.region(region.clone())}
    if let Some(key)=object_key{if !key.trim().is_empty(){remote=remote.key(key.clone())}}
    Ok(Box::new(remote))
   }
  }
 }
 pub async fn run(&self,request:&SyncRuntimeRequest)->Result<SyncResult,SyncRuntimeError>{
  if !request.settings.enabled{return Err(SyncRuntimeError::Disabled)}
  let provider=request.settings.provider.as_ref().ok_or(SyncRuntimeError::MissingSetting("provider"))?;
  let password=self.secret(&request.sync_password_secret).await?;
  let remote=self.build_remote(provider).await?;
  let sync_request=SyncRequest{
   password,local:request.local.clone(),base:request.base.clone(),
   secrets:request.include_secrets&&request.settings.include_secrets,
   base_secrets:request.base_includes_secrets,
   force:request.force_replace_remote,device:request.settings.device_id.clone()
  };
  sync_dyn(remote.as_ref(),&sync_request).await.map_err(Into::into)
 }
}
async fn sync_dyn<R:Remote+?Sized>(remote:&R,request:&SyncRequest)->Result<SyncResult,RemoteError>{
 // Keep the shared sync protocol generic over borrowed provider implementations.
 cloudsync::sync(remote,request).await
}

#[derive(Debug,Clone)]
pub struct SyncScheduler {
 interval:Duration,
 last_attempt:Option<Instant>,
 next_check:Instant,
 running:bool,
 dirty:bool,
}
impl SyncScheduler {
 pub fn new(interval:Duration,now:Instant)->Self {
  Self{interval:interval.max(Duration::from_secs(60)),last_attempt:None,next_check:now,running:false,dirty:true}
 }
 pub fn set_interval(&mut self,interval:Duration,now:Instant){
  self.interval=interval.max(Duration::from_secs(60));
  self.next_check=self.last_attempt.map(|t|t+self.interval).unwrap_or(now);
 }
 pub fn mark_dirty(&mut self){self.dirty=true;}
 pub fn begin(&mut self,now:Instant,automatic:bool)->bool{
  if self.running||automatic&&(!self.dirty||now<self.next_check){return false}
  self.running=true;self.last_attempt=Some(now);true
 }
 pub fn finish(&mut self,now:Instant,success:bool){
  self.running=false;self.next_check=now+self.interval;
  if success{self.dirty=false;}
 }
 pub fn due(&self,now:Instant)->bool{!self.running&&self.dirty&&now>=self.next_check}
 pub fn is_running(&self)->bool{self.running}
 pub fn interval(&self)->Duration{self.interval}
}

pub fn summarize(result:&SyncResult)->SyncResultSummary{
 SyncResultSummary{uploaded:result.uploaded,created:result.created,changed:result.changed,conflicts:result.conflicts,remote_device:result.remote_device.clone()}
}
