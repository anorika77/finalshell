use serde::{Deserialize,Serialize};
use serde_json::Value;
use std::collections::{BTreeMap,BTreeSet};
pub const PAYLOAD_SCHEMA:u32=1;
#[derive(Debug,Clone,Default,Serialize,Deserialize,PartialEq)]
#[serde(rename_all="camelCase")]
pub struct Payload{pub schema:u32,#[serde(default,skip_serializing_if="String::is_empty")]pub device:String,#[serde(default,skip_serializing_if="Option::is_none")]pub updated_at:Option<String>,#[serde(default)]pub folders:Vec<Value>,#[serde(default)]pub hosts:Vec<Value>,#[serde(default)]pub settings:BTreeMap<String,Value>,#[serde(default,skip_serializing_if="BTreeMap::is_empty")]pub secrets:BTreeMap<String,String>}
#[derive(Debug,Clone,Default,PartialEq,Eq)]pub struct MergeReport{pub conflicts:usize}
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
