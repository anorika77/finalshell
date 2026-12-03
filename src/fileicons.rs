//! VS Code-compatible file icon theme metadata and VSIX loading.
//! The module parses extension packages without executing extension code.
use serde::Deserialize;
use std::{collections::BTreeMap,io::{Cursor,Read},path::{Component,Path},sync::Arc};

pub const MAX_VSIX_SIZE:usize=50<<20;
const MAX_ENTRIES:usize=20_000;
const MAX_PACKAGE_JSON:usize=1<<20;
const MAX_THEME_JSON:usize=16<<20;
const MAX_ICON_FILE:usize=4<<20;
const MAX_ICON_TOTAL:usize=96<<20;

#[derive(Debug)]
pub enum FileIconError{TooLarge,NotVsix,NoThemes,InvalidJson(String),Io(String),UnsafePath}
impl std::fmt::Display for FileIconError{fn fmt(&self,f:&mut std::fmt::Formatter<'_>)->std::fmt::Result{match self{Self::TooLarge=>f.write_str("VSIX or theme contents exceed safety limits"),Self::NotVsix=>f.write_str("not a VS Code extension package"),Self::NoThemes=>f.write_str("extension has no file icon themes"),Self::InvalidJson(e)=>write!(f,"invalid icon theme JSON: {e}"),Self::Io(e)=>write!(f,"VSIX read error: {e}"),Self::UnsafePath=>f.write_str("theme path leaves the extension package")}}}
impl std::error::Error for FileIconError{}
#[derive(Debug,Clone,PartialEq,Eq)]
pub struct ThemeInfo{pub id:String,pub label:String,pub path:String}
#[derive(Debug,Clone)]
pub struct Extension{pub id:String,pub version:String,pub themes:Vec<ThemeInfo>,files:Arc<BTreeMap<String,Vec<u8>>>}
#[derive(Debug,Clone,Default,Deserialize)]
#[serde(rename_all="camelCase")]
struct Associations{file:Option<String>,folder:Option<String>,folder_expanded:Option<String>,root_folder:Option<String>,root_folder_expanded:Option<String>,file_names:Option<BTreeMap<String,String>>,file_extensions:Option<BTreeMap<String,String>>,language_ids:Option<BTreeMap<String,String>>,folder_names:Option<BTreeMap<String,String>>,folder_names_expanded:Option<BTreeMap<String,String>>,root_folder_names:Option<BTreeMap<String,String>>,root_folder_names_expanded:Option<BTreeMap<String,String>>}
#[derive(Debug,Clone,Deserialize)]
#[serde(rename_all="camelCase")]
struct IconDefinition{icon_path:Option<String>,font_character:Option<String>,font_color:Option<String>,font_size:Option<String>,font_id:Option<String>}
#[derive(Debug,Clone,Deserialize)]
struct FontDefinition{id:Option<String>,src:Option<Vec<FontSource>>,size:Option<String>}
#[derive(Debug,Clone,Deserialize)]
struct FontSource{path:Option<String>,format:Option<String>}
#[derive(Debug,Clone,Deserialize)]
#[serde(rename_all="camelCase")]
struct ThemeDocument{#[serde(default)]icon_definitions:BTreeMap<String,IconDefinition>,#[serde(default)]fonts:Vec<FontDefinition>,#[serde(flatten)]associations:Associations,light:Option<Associations>}
#[derive(Debug,Clone)]
pub enum IconContent{Image(Arc<Vec<u8>>),Glyph{character:char,font_id:String,color:Option<String>,scale:Option<f32>,font_data:Option<Arc<Vec<u8>>>,font_format:Option<String>}}
#[derive(Debug,Clone)]
pub struct Icon{pub id:String,pub content:IconContent}
#[derive(Debug,Clone)]
struct Font{data:Arc<Vec<u8>>,format:Option<String>,size:Option<f32>}
#[derive(Debug,Clone)]
pub struct Theme{definitions:BTreeMap<String,Icon>,file_names:BTreeMap<String,String>,extensions:BTreeMap<String,String>,languages:BTreeMap<String,String>,folders:BTreeMap<String,String>,folders_open:BTreeMap<String,String>,root_folders:BTreeMap<String,String>,root_folders_open:BTreeMap<String,String>,file:Option<String>,folder:Option<String>,folder_open:Option<String>,root_folder:Option<String>,root_folder_open:Option<String>}

fn jsonc(data:&[u8])->Vec<u8>{
 let data=data.strip_prefix(&[0xef,0xbb,0xbf]).unwrap_or(data);let mut out=Vec::with_capacity(data.len());let mut i=0;let mut string=false;let mut escape=false;
 while i<data.len(){let c=data[i];if string{out.push(c);if escape{escape=false}else if c==b'\\'{escape=true}else if c==b'"'{string=false}i+=1;continue}
 if c==b'"'{string=true;out.push(c);i+=1;continue}
 if c==b'/'&&i+1<data.len()&&data[i+1]==b'/'{i+=2;while i<data.len()&&data[i]!=b'\n'{i+=1}continue}
 if c==b'/'&&i+1<data.len()&&data[i+1]==b'*'{i+=2;while i+1<data.len()&&!(data[i]==b'*'&&data[i+1]==b'/'){i+=1}i=(i+2).min(data.len());continue}
 if c==b','{let mut j=i+1;while j<data.len()&&data[j].is_ascii_whitespace(){j+=1}if j<data.len()&&(data[j]==b'}'||data[j]==b']'){i+=1;continue}}
 out.push(c);i+=1;
 }out
}
fn safe_join(base:&str,rel:&str)->Result<String,FileIconError>{
 if rel.is_empty()||rel.starts_with('/')||rel.contains(':')||rel.contains('\\'){return Err(FileIconError::UnsafePath)}
 let mut parts:Vec<&str>=base.split('/').filter(|x|!x.is_empty()).collect();
 for c in Path::new(rel).components(){match c{Component::Normal(s)=>parts.push(s.to_str().ok_or(FileIconError::UnsafePath)?),Component::CurDir=>{},_=>return Err(FileIconError::UnsafePath)}}
 Ok(parts.join("/"))
}
fn map_lower(m:Option<BTreeMap<String,String>>)->BTreeMap<String,String>{m.unwrap_or_default().into_iter().map(|(k,v)|(k.to_lowercase(),v)).collect()}
fn merge_map(mut a:BTreeMap<String,String>,b:Option<BTreeMap<String,String>>,lower:bool)->BTreeMap<String,String>{if let Some(b)=b{for(k,v)in b{a.insert(if lower{k.to_lowercase()}else{k},v);}}a}
fn parse_glyph(s:&str)->Option<char>{if let Some(h)=s.strip_prefix('\\'){u32::from_str_radix(h,16).ok().and_then(char::from_u32)}else{let mut c=s.chars();let first=c.next()?;if c.next().is_none(){Some(first)}else{None}}}
fn parse_scale(s:Option<&str>)->Option<f32>{let s=s?;if let Some(v)=s.strip_suffix('%'){v.parse::<f32>().ok().filter(|x|*x>0.0).map(|x|x/100.0)}else if let Some(v)=s.strip_suffix("px"){v.parse::<f32>().ok().filter(|x|*x>0.0).map(|x|x/13.0)}else{None}}
impl Extension{
 pub fn from_vsix(data:&[u8])->Result<Self,FileIconError>{
  if data.len()>MAX_VSIX_SIZE{return Err(FileIconError::TooLarge)}
  let mut zip=zip::ZipArchive::new(Cursor::new(data)).map_err(|_|FileIconError::NotVsix)?;
  if zip.len()>MAX_ENTRIES{return Err(FileIconError::TooLarge)}
  let mut files=BTreeMap::new();
  for i in 0..zip.len(){let mut f=zip.by_index(i).map_err(|e|FileIconError::Io(e.to_string()))?;let name=f.name().replace('\\',"/");if !name.starts_with("extension/")||name.ends_with('/')||name.split('/').any(|p|p==".."||p.is_empty()){continue}if name=="extension/package.json"{if f.size()>MAX_PACKAGE_JSON as u64{return Err(FileIconError::TooLarge)}}let mut bytes=Vec::new();f.take((MAX_VSIX_SIZE+1)as u64).read_to_end(&mut bytes).map_err(|e|FileIconError::Io(e.to_string()))?;files.insert(name.trim_start_matches("extension/").to_string(),bytes);}
  let package=files.get("package.json").ok_or(FileIconError::NotVsix)?;
  let pkg:serde_json::Value=serde_json::from_slice(&jsonc(package)).map_err(|e|FileIconError::InvalidJson(e.to_string()))?;
  let name=pkg.get("name").and_then(|v|v.as_str()).filter(|s|valid_id(s)).ok_or(FileIconError::NotVsix)?;
  let publisher=pkg.get("publisher").and_then(|v|v.as_str()).filter(|s|valid_id(s)).ok_or(FileIconError::NotVsix)?;
  let version=pkg.get("version").and_then(|v|v.as_str()).unwrap_or("").to_string();
  let mut themes=Vec::new();
  if let Some(items)=pkg.pointer("/contributes/iconThemes").and_then(|v|v.as_array()){
   for t in items{let id=t.get("id").and_then(|v|v.as_str()).unwrap_or("");let path=t.get("path").and_then(|v|v.as_str()).unwrap_or("");if id.is_empty(){continue}let path=safe_join("",path)?;if !files.contains_key(&path){continue}let mut label=t.get("label").and_then(|v|v.as_str()).unwrap_or(id).to_string();if label.starts_with('%')&&label.ends_with('%'){if let Some(nls)=files.get("package.nls.json").and_then(|b|serde_json::from_slice::<serde_json::Value>(&jsonc(b)).ok()){if let Some(v)=nls.get(&label[1..label.len()-1]){label=v.as_str().or_else(||v.get("message").and_then(|m|m.as_str())).unwrap_or(&label).to_string();}}}themes.push(ThemeInfo{id:id.into(),label,path});}
  }
  if themes.is_empty(){return Err(FileIconError::NoThemes)}
  Ok(Self{id:format!("{publisher}.{name}"),version,themes,files:Arc::new(files)})
 }
 pub fn load_theme(&self,id:&str)->Result<Theme,FileIconError>{
  let info=self.themes.iter().find(|t|t.id==id).ok_or(FileIconError::NoThemes)?;
  let data=self.files.get(&info.path).ok_or(FileIconError::NoThemes)?;
  if data.len()>MAX_THEME_JSON{return Err(FileIconError::TooLarge)}
  let doc:ThemeDocument=serde_json::from_slice(&jsonc(data)).map_err(|e|FileIconError::InvalidJson(e.to_string()))?;
  let base=info.path.rsplit_once('/').map(|x|x.0).unwrap_or("");
  let mut fonts=BTreeMap::new();let mut total=0usize;let mut first=String::new();
  for f in &doc.fonts{let id=f.id.clone().unwrap_or_default();if first.is_empty(){first=id.clone()}for src in f.src.iter().flatten(){let Some(p)=src.path.as_deref()else{continue};let path=safe_join(base,p)?;let Some(bytes)=self.files.get(&path)else{continue};if bytes.len()>MAX_ICON_FILE||total.saturating_add(bytes.len())>MAX_ICON_TOTAL{continue}total+=bytes.len();fonts.insert(id.clone(),Font{data:Arc::new(bytes.clone()),format:src.format.clone(),size:parse_scale(f.size.as_deref())});break;}}
  let mut definitions=BTreeMap::new();
  for(id,d)in doc.icon_definitions{if let Some(p)=d.icon_path{if let Ok(path)=safe_join(base,&p){if let Some(b)=self.files.get(&path){if b.len()<=MAX_ICON_FILE&&total.saturating_add(b.len())<=MAX_ICON_TOTAL{total+=b.len();definitions.insert(id.clone(),Icon{id,content:IconContent::Image(Arc::new(b.clone()))});}}}continue}
   if let Some(g)=d.font_character.as_deref().and_then(parse_glyph){let font_id=d.font_id.filter(|s|!s.is_empty()).unwrap_or_else(||first.clone());let font=fonts.get(&font_id);definitions.insert(id.clone(),Icon{id,content:IconContent::Glyph{character:g,font_id,color:d.font_color,scale:parse_scale(d.font_size.as_deref()).or_else(||font.and_then(|f|f.size)),font_data:font.map(|f|f.data.clone()),font_format:font.and_then(|f|f.format.clone())}});}
  }
  let mut a=doc.associations;let light=doc.light.unwrap_or_default();
  let file_names=merge_map(map_lower(a.file_names.take()),light.file_names,false);
  let extensions=merge_map(map_lower(a.file_extensions.take()),light.file_extensions,false);
  let languages=merge_map(a.language_ids.take().unwrap_or_default(),light.language_ids,false);
  let folders=merge_map(map_lower(a.folder_names.take()),light.folder_names,false);
  let folders_open=merge_map(map_lower(a.folder_names_expanded.take()),light.folder_names_expanded,false);
  let root_folders=merge_map(map_lower(a.root_folder_names.take()),light.root_folder_names,false);
  let root_folders_open=merge_map(map_lower(a.root_folder_names_expanded.take()),light.root_folder_names_expanded,false);
  Ok(Theme{definitions,file_names,extensions,languages,folders,folders_open,root_folders,root_folders_open,file:a.file,folder:a.folder,folder_open:a.folder_expanded,root_folder:a.root_folder,root_folder_open:a.root_folder_expanded})
 }
}
fn valid_id(s:&str)->bool{!s.is_empty()&&s.len()<=128&&s.bytes().all(|c|c.is_ascii_alphanumeric()||c==b'-'||c==b'_')}
impl Theme{
 pub fn icon(&self,id:&str)->Option<&Icon>{self.definitions.get(id)}
 pub fn file_icon(&self,name:&str)->Option<&Icon>{
  let lower=name.to_lowercase();if let Some(id)=self.file_names.get(&lower){if let Some(i)=self.icon(id){return Some(i)}}
  for(i,c)in lower.char_indices(){if c=='.'&&i+1<lower.len(){if let Some(id)=self.extensions.get(&lower[i+1..]){if let Some(icon)=self.icon(id){return Some(icon)}}}}
  if let Some(lang)=language_id(name){if let Some(id)=self.languages.get(lang){if let Some(icon)=self.icon(id){return Some(icon)}}}
  self.file.as_deref().and_then(|id|self.icon(id))
 }
 pub fn folder_icon(&self,name:&str,open:bool,root:bool)->Option<&Icon>{
  let n=name.to_lowercase();if root{if open{if let Some(id)=self.root_folders_open.get(&n){if let Some(i)=self.icon(id){return Some(i)}}}if let Some(id)=self.root_folders.get(&n){if let Some(i)=self.icon(id){return Some(i)}}if open{if let Some(id)=self.root_folder_open.as_deref().and_then(|x|self.icon(x)){return Some(id)}}if let Some(id)=self.root_folder.as_deref().and_then(|x|self.icon(x)){return Some(id)}}
  if open{if let Some(id)=self.folders_open.get(&n){if let Some(i)=self.icon(id){return Some(i)}}}if let Some(id)=self.folders.get(&n){if let Some(i)=self.icon(id){return Some(i)}}if open{if let Some(i)=self.folder_open.as_deref().and_then(|x|self.icon(x)){return Some(i)}}self.folder.as_deref().and_then(|x|self.icon(x))
 }
}
fn language_id(name:&str)->Option<&'static str>{let n=name.to_ascii_lowercase();let ext=n.rsplit_once('.')?.1;Some(match ext{"rs"=>"rust","go"=>"go","py"=>"python","js"=>"javascript","jsx"=>"javascriptreact","ts"=>"typescript","tsx"=>"typescriptreact","json"=>"json","toml"=>"toml","yaml"|"yml"=>"yaml","md"=>"markdown","html"=>"html","css"=>"css","scss"=>"scss","sh"=>"shellscript","sql"=>"sql","java"=>"java","c"=>"c","h"=>"c","cpp"|"cc"|"cxx"=>"cpp","hpp"=>"cpp","cs"=>"csharp","php"=>"php","rb"=>"ruby","swift"=>"swift","kt"=>"kotlin","xml"=>"xml","vue"=>"vue","svelte"=>"svelte","dart"=>"dart","lua"=>"lua","pl"=>"perl","r"=>"r","ex"|"exs"=>"elixir","erl"|"hrl"=>"erlang","hs"=>"haskell","zig"=>"zig","proto"=>"proto","graphql"=>"graphql","dockerfile"=>"dockerfile",_=>return None})}
