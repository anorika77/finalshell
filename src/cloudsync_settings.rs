use serde::{Deserialize,Serialize};

/// Persistable provider selection. Credentials are deliberately stored by
/// secret reference, never inline in the ordinary settings document.
#[derive(Debug,Clone,Serialize,Deserialize,PartialEq,Eq)]
#[serde(tag="provider",rename_all="snake_case")]
pub enum CloudProviderConfig{
 Disabled,
 WebDav{url:String,username_secret:Option<String>,password_secret:Option<String>},
 GitHubGist{gist_id:Option<String>,token_secret:String,api_base_url:Option<String>},
 S3{endpoint:String,region:String,bucket:String,object_key:Option<String>,access_key_secret:String,secret_key_secret:String},
}
#[derive(Debug,Clone,Serialize,Deserialize,PartialEq,Eq)]
#[serde(rename_all="camelCase")]
pub struct CloudSyncSettings{
 #[serde(default)]pub enabled:bool,
 #[serde(default)]pub include_secrets:bool,
 #[serde(default)]pub conflict_policy:ConflictPolicy,
 #[serde(default)]pub provider:Option<CloudProviderConfig>,
 #[serde(default)]pub device_id:String,
 #[serde(default)]pub last_sync_at:Option<String>,
 #[serde(default)]pub last_remote_version:Option<String>,
}
#[derive(Debug,Clone,Copy,Serialize,Deserialize,PartialEq,Eq,Default)]
#[serde(rename_all="snake_case")]
pub enum ConflictPolicy{#[default]KeepLocal,KeepRemote,Ask}
