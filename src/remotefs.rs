use std::{collections::HashSet, path::{Path, PathBuf}};
use crate::sftp::{RemoteEntry, RemoteFileType, SftpClient, SftpError};

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct TransferProgress { pub files: u64, pub bytes: u64 }
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SearchHit { pub path: String, pub name: String, pub is_dir: bool }

fn remote_join(parent:&str,name:&str)->String {
    if parent=="/" { format!("/{name}") } else { format!("{}/{name}",parent.trim_end_matches('/')) }
}
fn is_dir(e:&RemoteEntry)->bool { e.file_type==RemoteFileType::Directory }
fn local_inside(root:&Path, child:&Path)->bool {
    child.strip_prefix(root).is_ok()
}

pub fn valid_name(name:&str)->bool {
    !name.is_empty() && name!="." && name!=".." && !name.contains('/') && !name.contains('\0')
}

pub async fn list_sorted(client:&SftpClient,path:&str)->Result<Vec<RemoteEntry>,SftpError>{
    let mut entries=client.list_dir(path).await?;
    entries.sort_by(|a,b| {
        let ad=a.file_type==RemoteFileType::Directory;
        let bd=b.file_type==RemoteFileType::Directory;
        bd.cmp(&ad).then_with(||a.name.to_lowercase().cmp(&b.name.to_lowercase()))
    });
    Ok(entries)
}

pub async fn remote_size(client:&SftpClient,path:&str)->Result<u64,SftpError>{
    let root=client.metadata(path).await?;
    if !is_dir(&root){return Ok(root.size)}
    let mut total=0u64;let mut stack=vec![path.to_owned()];
    while let Some(dir)=stack.pop(){
        for entry in client.list_dir(&dir).await? {
            match entry.file_type {
                RemoteFileType::Directory=>stack.push(entry.path),
                RemoteFileType::File=>total=total.saturating_add(entry.size),
                RemoteFileType::Symlink|RemoteFileType::Other=>{}
            }
        }
    }
    Ok(total)
}

pub async fn upload_tree(client:&SftpClient,local:&Path,remote_parent:&str)->Result<TransferProgress,SftpError>{
    let meta=tokio::fs::symlink_metadata(local).await?;
    let root_name=local.file_name().map(|s|s.to_string_lossy().into_owned()).unwrap_or_else(||"upload".into());
    let remote_root=remote_join(remote_parent,&root_name);
    let mut progress=TransferProgress::default();
    if meta.file_type().is_symlink(){return Ok(progress)}
    if meta.is_file(){
        let n=client.upload(local.to_path_buf(),&remote_root).await?;
        progress.files=1;progress.bytes=n;return Ok(progress)
    }
    client.create_dir(&remote_root).await?;
    let mut stack=vec![(local.to_path_buf(),remote_root)];
    while let Some((dir,remote_dir))=stack.pop(){
        let mut rd=tokio::fs::read_dir(&dir).await?;
        while let Some(item)=rd.next_entry().await? {
            let p=item.path();let md=tokio::fs::symlink_metadata(&p).await?;
            if md.file_type().is_symlink(){continue}
            let name=item.file_name().to_string_lossy().into_owned();
            if !valid_name(&name){continue}
            let target=remote_join(&remote_dir,&name);
            if md.is_dir(){client.create_dir(&target).await?;stack.push((p,target));}
            else if md.is_file(){let n=client.upload(p,&target).await?;progress.files+=1;progress.bytes=progress.bytes.saturating_add(n);}
        }
    }
    Ok(progress)
}

pub async fn download_tree(client:&SftpClient,remote:&str,local_parent:&Path)->Result<(PathBuf,TransferProgress),SftpError>{
    let root=client.metadata(remote).await?;
    let name=Path::new(remote).file_name().map(|s|s.to_string_lossy().into_owned()).unwrap_or_else(||"download".into());
    let local_root=local_parent.join(name);
    let mut progress=TransferProgress::default();
    if root.file_type!=RemoteFileType::Directory {
        let n=client.download(remote,&local_root).await?;
        progress.files=1;progress.bytes=n;return Ok((local_root,progress))
    }
    tokio::fs::create_dir_all(&local_root).await?;
    let mut stack=vec![(remote.to_owned(),local_root.clone())];
    while let Some((remote_dir,local_dir))=stack.pop(){
        for entry in client.list_dir(&remote_dir).await? {
            if !valid_name(&entry.name){continue}
            let target=local_dir.join(&entry.name);
            if !local_inside(&local_root,&target){continue}
            match entry.file_type {
                RemoteFileType::Directory=>{tokio::fs::create_dir_all(&target).await?;stack.push((entry.path,target));}
                RemoteFileType::File=>{let n=client.download(&entry.path,&target).await?;progress.files+=1;progress.bytes=progress.bytes.saturating_add(n);}
                RemoteFileType::Symlink|RemoteFileType::Other=>{}
            }
        }
    }
    Ok((local_root,progress))
}

pub async fn remove_all(client:&SftpClient,path:&str)->Result<(),SftpError>{
    let entry=client.metadata(path).await?;
    if !is_dir(&entry){return client.remove_file(path).await}
    let mut dirs=vec![path.to_owned()];let mut postorder=Vec::new();
    while let Some(dir)=dirs.pop(){
        postorder.push(dir.clone());
        for child in client.list_dir(&dir).await? {
            if !valid_name(&child.name){continue}
            if is_dir(&child){dirs.push(child.path)}else{client.remove_file(&child.path).await?;}
        }
    }
    for dir in postorder.into_iter().rev(){client.remove_dir(&dir).await?;}
    Ok(())
}

pub async fn rename_checked(client:&SftpClient,path:&str,new_name:&str)->Result<String,SftpError>{
    if !valid_name(new_name){return Err(SftpError::Protocol("invalid remote file name".into()))}
    let parent=Path::new(path).parent().and_then(Path::to_str).unwrap_or("/");
    let target=remote_join(parent,new_name);
    if target==path{return Ok(target)}
    if client.metadata(&target).await.is_ok(){return Err(SftpError::Protocol(format!("destination already exists: {target}")))}
    client.rename(path,&target).await?;Ok(target)
}

pub async fn search(client:&SftpClient,root:&str,query:&str,max_hits:usize)->Result<Vec<SearchHit>,SftpError>{
    let q=query.to_lowercase();let mut hits=Vec::new();let mut seen=HashSet::new();let mut stack=vec![root.to_owned()];
    while let Some(dir)=stack.pop(){
        for e in client.list_dir(&dir).await? {
            if !valid_name(&e.name)||!seen.insert(e.path.clone()){continue}
            let directory=is_dir(&e);
            if e.name.to_lowercase().contains(&q){hits.push(SearchHit{path:e.path.clone(),name:e.name.clone(),is_dir:directory});if hits.len()>=max_hits{return Ok(hits)}}
            if directory{stack.push(e.path);}
        }
    }
    Ok(hits)
}

pub async fn read_text(client:&SftpClient,path:&str,max_bytes:usize)->Result<Vec<u8>,SftpError>{
    let data=client.read_file(path).await?;
    if data.len()>max_bytes{return Err(SftpError::Protocol(format!("remote text file exceeds {max_bytes} bytes")))}
    if data.iter().take(8000).any(|b|*b==0){return Err(SftpError::Protocol("binary file cannot be opened as text".into()))}
    Ok(data)
}

pub async fn save_text(client:&SftpClient,path:&str,data:&[u8])->Result<(),SftpError>{
    let parent=Path::new(path).parent().and_then(Path::to_str).unwrap_or("/");
    let base=Path::new(path).file_name().and_then(|s|s.to_str()).unwrap_or("file");
    let nonce=std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap_or_default().as_nanos();
    let tmp=remote_join(parent,&format!(".{base}.finallyshell-{nonce:x}.tmp"));
    client.write_file(&tmp,data).await?;
    if let Err(e)=client.rename(&tmp,path).await {let _=client.remove_file(&tmp).await;return Err(e)}
    Ok(())
}

/// A local selection packed as a gzip-compressed tar stream.
pub fn write_archive(paths:&[PathBuf])->Result<Vec<u8>,SftpError>{
    use flate2::{write::GzEncoder,Compression};
    use std::io::Cursor;
    if paths.is_empty(){return Err(SftpError::Protocol("nothing to archive".into()))}
    let encoder=GzEncoder::new(Vec::new(),Compression::fast());
    let mut builder=tar::Builder::new(encoder);
    for p in paths{
        let name=p.file_name().ok_or_else(||SftpError::Protocol(format!("invalid archive path: {}",p.display())))?;
        builder.append_path_with_name(p,name).map_err(SftpError::Io)?;
    }
    let encoder=builder.into_inner().map_err(SftpError::Io)?;
    encoder.finish().map_err(SftpError::Io)
}

/// Extracts a gzip tar archive without permitting paths to escape the destination.
/// The tar crate's unpack_in applies path and symlink containment checks.
pub fn extract_archive(data:&[u8],destination:&Path)->Result<(),SftpError>{
    use flate2::read::GzDecoder;
    let decoder=GzDecoder::new(std::io::Cursor::new(data));
    let mut archive=tar::Archive::new(decoder);
    std::fs::create_dir_all(destination)?;
    for item in archive.entries().map_err(SftpError::Io)?{
        let mut entry=item.map_err(SftpError::Io)?;
        let relative=entry.path().map_err(SftpError::Io)?.into_owned();
        if relative.as_os_str().is_empty()||relative.components().any(|c|matches!(c,std::path::Component::ParentDir|std::path::Component::RootDir|std::path::Component::Prefix(_))){
            return Err(SftpError::Protocol(format!("unsafe path in archive: {}",relative.display())))
        }
        if !entry.unpack_in(destination).map_err(SftpError::Io)?{
            return Err(SftpError::Protocol(format!("archive entry escapes destination: {}",relative.display())))
        }
    }
    Ok(())
}

fn shell_quote(value:&str)->String{
    format!("'{}'",value.replace("'","'\\''"))
}

/// Uploads a selection through one SSH exec channel instead of issuing
/// an SFTP round trip for every small file.
pub async fn upload_archive(client:&SftpClient,paths:&[PathBuf],remote_dir:&str)->Result<u64,SftpError>{
    let data=write_archive(paths)?;
    let command=format!("mkdir -p -- {} && cd {} && tar -xzof -",shell_quote(remote_dir),shell_quote(remote_dir));
    let size=data.len() as u64;
    let output=client.exec_script(&command,&data,std::time::Duration::from_secs(1800),1024*1024).await?;
    if output.exit_status!=Some(0){
        return Err(SftpError::Protocol(String::from_utf8_lossy(&output.stderr).trim().to_string().if_empty("remote tar extraction failed")));
    }
    Ok(size)
}

/// Downloads several sibling remote entries in one tar stream. The returned
/// archive is bounded to 128 MiB to keep the buffered SSH execution safe.
pub async fn download_archive(client:&SftpClient,paths:&[String],local_dir:&Path)->Result<PathBuf,SftpError>{
    use std::path::Path;
    if paths.is_empty(){return Err(SftpError::Protocol("nothing to transfer".into()))}
    let parent=Path::new(&paths[0]).parent().and_then(Path::to_str).unwrap_or("/");
    let mut names=Vec::with_capacity(paths.len());
    for p in paths{
        let pp=Path::new(p).parent().and_then(Path::to_str).unwrap_or("/");
        if pp!=parent{return Err(SftpError::Protocol(format!("{p} is not in {parent}")))}
        let name=Path::new(p).file_name().and_then(|s|s.to_str()).ok_or_else(||SftpError::Protocol("invalid remote file name".into()))?;
        if !valid_name(name){return Err(SftpError::Protocol("invalid remote file name".into()))}
        names.push(name.to_owned());
    }
    let args=names.iter().map(|n|shell_quote(n)).collect::<Vec<_>>().join(" ");
    let command=format!("cd {} && COPYFILE_DISABLE=1 tar -czf - -- {}",shell_quote(parent),args);
    let output=client.exec_script(&command,&[],std::time::Duration::from_secs(1800),128*1024*1024).await?;
    if output.exit_status!=Some(0){
        return Err(SftpError::Protocol(String::from_utf8_lossy(&output.stderr).trim().to_string().if_empty("remote tar download failed")));
    }
    std::fs::create_dir_all(local_dir)?;
    extract_archive(&output.stdout,local_dir)?;
    Ok(local_dir.join(&names[0]))
}

trait EmptyFallback{fn if_empty(self,fallback:&str)->String;}
impl EmptyFallback for String{fn if_empty(self,fallback:&str)->String{if self.is_empty(){fallback.into()}else{self}}}

use std::{collections::{HashMap,VecDeque},sync::{Arc,atomic::{AtomicBool,Ordering}},time::{SystemTime,UNIX_EPOCH}};
use tokio::sync::Mutex;

#[derive(Debug,Clone,PartialEq,Eq)]
pub enum MoveFailure { InvalidName,SourceMissing,DestinationExists,FolderCollision,MoveIntoItself,Other(String) }
#[derive(Debug,Clone,PartialEq,Eq)]
pub struct MoveResult { pub source:String,pub destination:String,pub error:Option<MoveFailure> }

/// Moves selected siblings independently. Existing destinations are never
/// overwritten; a directory is never merged into another directory.
pub async fn move_entries(client:&SftpClient,source_dir:&str,names:&[String],destination_dir:&str)->Vec<MoveResult>{
    let mut results=Vec::with_capacity(names.len());
    for name in names{
        let source=remote_join(source_dir,name);let destination=remote_join(destination_dir,name);
        let mut error=None;
        if !valid_name(name){error=Some(MoveFailure::InvalidName)}
        else if source_dir==destination_dir{ }
        else{
            match client.metadata(&source).await{
                Err(_)=>error=Some(MoveFailure::SourceMissing),
                Ok(src)=>{
                    if src.file_type==RemoteFileType::Directory && (destination_dir==source || destination_dir.starts_with(&(source.trim_end_matches('/') .to_owned()+"/"))){
                        error=Some(MoveFailure::MoveIntoItself);
                    }else{
                        match client.metadata(&destination).await{
                            Ok(dst)=>error=Some(if src.file_type==RemoteFileType::Directory||dst.file_type==RemoteFileType::Directory{MoveFailure::FolderCollision}else{MoveFailure::DestinationExists}),
                            Err(_)=>if let Err(e)=client.rename(&source,&destination).await{error=Some(MoveFailure::Other(e.to_string()))}
                        }
                    }
                }
            }
        }
        results.push(MoveResult{source,destination,error});
    }
    results
}

pub async fn mkdir_checked(client:&SftpClient,parent:&str,name:&str)->Result<String,SftpError>{
    if !valid_name(name){return Err(SftpError::Protocol("invalid remote file name".into()))}
    let target=remote_join(parent,name);
    if client.metadata(&target).await.is_ok(){return Err(SftpError::Protocol(format!("destination already exists: {target}")))}
    client.create_dir(&target).await?;Ok(target)
}

pub async fn create_empty_file(client:&SftpClient,parent:&str,name:&str)->Result<String,SftpError>{
    if !valid_name(name){return Err(SftpError::Protocol("invalid remote file name".into()))}
    let target=remote_join(parent,name);
    if client.metadata(&target).await.is_ok(){return Err(SftpError::Protocol(format!("destination already exists: {target}")))}
    client.write_file(&target,&[]).await?;Ok(target)
}

#[derive(Debug,Clone,Copy,PartialEq,Eq)]
pub enum TransferKind { Upload,Download,ArchiveUpload,ArchiveDownload }
#[derive(Debug,Clone,Copy,PartialEq,Eq)]
pub enum TransferState { Queued,Running,Completed,Failed,Cancelled }
#[derive(Debug,Clone,PartialEq,Eq)]
pub struct TransferJob {
    pub id:u64,pub kind:TransferKind,pub source:String,pub destination:String,
    pub state:TransferState,pub bytes_done:u64,pub files_done:u64,pub error:Option<String>
}
#[derive(Clone)]
pub struct TransferTicket { pub id:u64,cancelled:Arc<AtomicBool> }
impl TransferTicket { pub fn is_cancelled(&self)->bool{self.cancelled.load(Ordering::Acquire)} }
struct QueueItem { job:TransferJob,cancelled:Arc<AtomicBool> }
#[derive(Default)]
struct QueueState { next_id:u64,items:HashMap<u64,QueueItem>,pending:VecDeque<u64>,active:Option<u64> }
/// A single-active-job transfer queue. The UI/worker claims the next ticket,
/// checks cancellation between I/O chunks and reports progress through update.
#[derive(Clone,Default)]
pub struct TransferQueue { inner:Arc<Mutex<QueueState>> }
impl TransferQueue {
 pub async fn enqueue(&self,kind:TransferKind,source:impl Into<String>,destination:impl Into<String>)->u64{
  let mut q=self.inner.lock().await;q.next_id=q.next_id.max(1);
  let id=q.next_id;q.next_id=q.next_id.saturating_add(1);
  let job=TransferJob{id,kind,source:source.into(),destination:destination.into(),state:TransferState::Queued,bytes_done:0,files_done:0,error:None};
  q.items.insert(id,QueueItem{job,cancelled:Arc::new(AtomicBool::new(false))});q.pending.push_back(id);id
 }
 pub async fn claim_next(&self)->Option<TransferTicket>{
  let mut q=self.inner.lock().await;if q.active.is_some(){return None}
  while let Some(id)=q.pending.pop_front(){
   let Some(item)=q.items.get_mut(&id) else{continue};
   if item.cancelled.load(Ordering::Acquire){item.job.state=TransferState::Cancelled;continue}
   item.job.state=TransferState::Running;q.active=Some(id);
   return Some(TransferTicket{id,cancelled:item.cancelled.clone()})
  }None
 }
 pub async fn update(&self,id:u64,bytes:u64,files:u64)->bool{
  let mut q=self.inner.lock().await;if let Some(item)=q.items.get_mut(&id){if item.job.state==TransferState::Running{item.job.bytes_done=bytes;item.job.files_done=files;return true}}false
 }
 pub async fn finish(&self,id:u64,result:Result<(),String>)->bool{
  let mut q=self.inner.lock().await;let Some(item)=q.items.get_mut(&id)else{return false};
  if item.cancelled.load(Ordering::Acquire){item.job.state=TransferState::Cancelled}
  else{match result{Ok(())=>item.job.state=TransferState::Completed,Err(e)=>{item.job.state=TransferState::Failed;item.job.error=Some(e)}}}
  if q.active==Some(id){q.active=None}true
 }
 pub async fn cancel(&self,id:u64)->bool{
  let mut q=self.inner.lock().await;let Some(item)=q.items.get_mut(&id)else{return false};
  item.cancelled.store(true,Ordering::Release);
  if item.job.state==TransferState::Queued{item.job.state=TransferState::Cancelled;q.pending.retain(|x|*x!=id)}
  true
 }
 pub async fn snapshot(&self)->Vec<TransferJob>{
  let q=self.inner.lock().await;let mut v:Vec<_>=q.items.values().map(|x|x.job.clone()).collect();v.sort_by_key(|x|x.id);v
 }
 pub async fn clear_finished(&self){let mut q=self.inner.lock().await;q.items.retain(|_,v|matches!(v.job.state,TransferState::Queued|TransferState::Running));}
}
