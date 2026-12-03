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
    if client.metadata(path).await.is_ok(){client.remove_file(path).await?;}
    if let Err(e)=client.rename(&tmp,path).await {let _=client.remove_file(&tmp).await;return Err(e)}
    Ok(())
}
