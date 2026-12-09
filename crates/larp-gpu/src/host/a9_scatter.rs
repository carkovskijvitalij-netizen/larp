//! Experimental fed-heap scatter on DIRECT; COPY remains the fallback.
//! A batch is eligible only if its writes are disjoint, all addresses
//! are word-aligned and its uploads and destination have known bounds.
use super::*;
use std::sync::OnceLock;
use std::sync::atomic::AtomicU64;
const SOURCE:&str=include_str!("a9_scatter.hlsl");
const DXIL:&[u8]=include_bytes!(concat!(env!("OUT_DIR"),"/a9_scatter.dxil"));
const MIN:usize=128;
const MAX:usize=8192;
static WORK:OnceLock<Option<(ID3D12RootSignature,ID3D12PipelineState,ID3D12Fence)>>=OnceLock::new();
static SEQUENCE:AtomicU64=AtomicU64::new(0);
static STATS:[AtomicU64;4]=[const{AtomicU64::new(0)};4];
fn enabled()->bool {
    static ON:OnceLock<bool>=OnceLock::new();
    *ON.get_or_init(|| {
        let on=std::env::var("LARP_A9_SCATTER").ok().as_deref()==Some("1");
        tracing::info!(on,"local perf A9: live scatter copy");
        on
    })
}
fn disjoint(spans:&mut [(u64,u64)])->bool {
    spans.sort_unstable();
    spans.iter().all(|&(a,b)|a<b) && spans.windows(2).all(|p|p[0].1<=p[1].0)
}
fn range(src:u64,dst:u64,len:u64,source_size:u64,dest_size:u64)->Option<[u32;4]> {
    if len==0 || len>4096 || (src|dst|len)&3!=0 ||
        src.checked_add(len)? > source_size.min(1u64<<32) ||
        dst.checked_add(len)? > dest_size.min(1u64<<32) {return None}
    Some([u32::try_from(src).ok()?,u32::try_from(dst).ok()?,(len/4) as u32,0])
}
fn create(host:&Host)->windows::core::Result<(ID3D12RootSignature,ID3D12PipelineState,ID3D12Fence)> {
    use windows::Win32::Graphics::Direct3D::{ID3DBlob,Fxc::D3DCompile};
    unsafe {
        let root=root_signature_from_params(&host.device,&[
            root_param_descriptor(D3D12_ROOT_PARAMETER_TYPE_SRV,0),
            root_param_descriptor(D3D12_ROOT_PARAMETER_TYPE_SRV,1),
            root_param_descriptor(D3D12_ROOT_PARAMETER_TYPE_UAV,0),
            root_param_constants(0,1),
        ])?;
        let make=|bytes:&[u8]| -> windows::core::Result<ID3D12PipelineState> {
            host.device.CreateComputePipelineState(&D3D12_COMPUTE_PIPELINE_STATE_DESC{
                pRootSignature:std::mem::transmute_copy(&root),
                CS:D3D12_SHADER_BYTECODE{pShaderBytecode:bytes.as_ptr().cast(),BytecodeLength:bytes.len()},
                ..Default::default()
            })
        };
        let compiled=if DXIL.is_empty() { None } else {
            match make(DXIL) {
                Ok(pso)=>{tracing::info!("A9 scatter: embedded DXC cs_6_0");Some(pso)},
                Err(e)=>{tracing::warn!(error=%e,"A9 scatter: DXIL refused; try FXC");None}
            }
        };
        let pso=if let Some(pso)=compiled {pso} else {
            let mut code:Option<ID3DBlob>=None;
            let mut errors:Option<ID3DBlob>=None;
            D3DCompile(SOURCE.as_ptr().cast(),SOURCE.len(),windows::core::s!("a9 scatter"),None,None,
                windows::core::s!("main"),windows::core::s!("cs_5_1"),0,0,&mut code,Some(&mut errors))?;
            let code=code.ok_or_else(windows::core::Error::empty)?;
            tracing::info!("A9 scatter: FXC fallback");
            make(std::slice::from_raw_parts(code.GetBufferPointer().cast::<u8>(),code.GetBufferSize()))?
        };
        let fence:ID3D12Fence=host.device.CreateFence(0,D3D12_FENCE_FLAG_NONE)?;
        Ok((root,pso,fence))
    }
}
impl Host {
    // Only called under submitted's lock from the unified send, before
    // sends_signal. We explicitly join earlier compute/copy work, and
    // subsequent COPY work waits for this write. The usual sends_signal
    // orders later COMPUTE work. Graphics queue order covers DIRECT.
    pub(super) fn a9_scatter(&self,number:u64,copies:&[CopyRef<'_>])->bool {
        if !enabled() || copies.len()<MIN {return false}
        let Some(first)=copies.iter().position(|c|matches!(c.class,CopyClass::Heap)) else{return false};
        let heap=&copies[first..];
        if heap.len()<MIN || heap.len()>MAX{return false}
        let dst=heap[0].to;
        let dst_key=dst.as_raw();
        if copies[..first].iter().any(|c|c.to.as_raw()==dst_key||c.from.as_raw()==dst_key){return false}
        let dest_desc=unsafe{dst.GetDesc()};
        if dest_desc.Dimension!=D3D12_RESOURCE_DIMENSION_BUFFER ||
            !dest_desc.Flags.contains(D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS){return false}
        let mut spans=Vec::with_capacity(heap.len());
        let mut groups:Vec<(&ID3D12Resource,u64,Vec<[u32;4]>)>=Vec::new();
        for c in heap {
            if !matches!(c.class,CopyClass::Heap)||c.to.as_raw()!=dst_key||c.from.as_raw()==dst_key{return false}
            let key=c.from.as_raw();
            let gi=match groups.iter().position(|g|g.0.as_raw()==key){
                Some(i)=>i,
                None=>{
                    if groups.len()>=16{return false}
                    let desc=unsafe{c.from.GetDesc()};
                    if desc.Dimension!=D3D12_RESOURCE_DIMENSION_BUFFER{return false}
                    groups.push((c.from,desc.Width,Vec::new()));groups.len()-1
                }
            };
            let Some(r)=range(c.offset,c.at,c.len,groups[gi].1,dest_desc.Width)else{return false};
            groups[gi].2.push(r);
            spans.push((c.at,c.at+c.len));
        }
        if !disjoint(&mut spans){STATS[3].fetch_add(1,Ordering::Relaxed);return false}
        // Only one batch-wide parameter upload. Every root descriptor
        // points at a 16-byte-aligned range of this buffer.
        let Some((root,pso,fence))=WORK.get_or_init(||match create(self){
            Ok(v)=>Some(v),Err(e)=>{tracing::warn!(error=%e,"A9 scatter pipeline unavailable; using COPY");None}
        }).as_ref()else{return false};
        let Some((params,mapped))=self.upload_buffer(Pool::Upload,(heap.len()*16) as u64)else{return false};
        let Some((lease,list))=self.small_list()else{return false};
        let mut base=0usize;
        for (_,_,ranges) in &groups {
            unsafe{std::ptr::copy_nonoverlapping(ranges.as_ptr().cast::<u8>(),mapped.add(base*16),ranges.len()*16)};
            base+=ranges.len();
        }
        // From here no fallback can emit the same writes twice.
        self.copy_send_refs(number,&copies[..first]);
        self.behind_copies(crate::queues::GRAPHICS);
        self.graphics_send(crate::queues::SEND_COPIES,|_|false);
        crate::cardzones::layer(&list,true,"layer: A9 scatter copy");
        let sent=unsafe{(||->windows::core::Result<()>{
            list.ResourceBarrier(&[transition(dst,D3D12_RESOURCE_STATE_COMMON,D3D12_RESOURCE_STATE_UNORDERED_ACCESS)]);
            list.SetComputeRootSignature(root);
            list.SetPipelineState(pso);
            list.SetComputeRootUnorderedAccessView(2,dst.GetGPUVirtualAddress());
            let mut at=0u64;
            for (src,_,ranges) in &groups {
                let count=ranges.len() as u32;
                list.SetComputeRootShaderResourceView(0,src.GetGPUVirtualAddress());
                list.SetComputeRootShaderResourceView(1,params.GetGPUVirtualAddress()+at);
                list.SetComputeRoot32BitConstants(3,1,(&count as *const u32).cast(),0);
                list.Dispatch(count,1,1);
                at+=u64::from(count)*16;
            }
            list.ResourceBarrier(&[transition(dst,D3D12_RESOURCE_STATE_UNORDERED_ACCESS,D3D12_RESOURCE_STATE_COMMON)]);
            crate::cardzones::layer_close(&list);
            list.Close()?;
            self.queues[crate::queues::GRAPHICS].ExecuteCommandLists(&[Some(list.cast()?)]);
            let v=SEQUENCE.fetch_add(1,Ordering::Relaxed)+1;
            self.queues[crate::queues::GRAPHICS].Signal(fence,v)?;
            self.copy_queue.Wait(fence,v)?;
            // Cover the scatter itself even if no ordinary copy follows.
            COPIES_UNSIGNALLED.store(true,Ordering::Relaxed);
            Ok(())
        })()};
        if let Err(e)=sent{fail(format_args!("A9 scatter submission failed ({e})"));}
        self.card_sent(crate::queues::GRAPHICS);
        keep_small(number,(lease,list),Vec::new());
        retire(params);
        STATS[0].fetch_add(1,Ordering::Relaxed);
        STATS[1].fetch_add(heap.len() as u64,Ordering::Relaxed);
        STATS[2].fetch_add(groups.len() as u64,Ordering::Relaxed);
        true
    }
}
pub(super) fn report(){
    let c=STATS.each_ref().map(|s|s.swap(0,Ordering::Relaxed));
    if c[0]+c[3]!=0{
        tracing::info!(batches=c[0],ranges=c[1],dispatches=c[2],overlapping_rejected=c[3],"local perf A9: live scatter copy");
    }
}
#[cfg(test)]
mod tests{
    use super::*;
    #[test]fn bounds_alignment_and_disjointness(){
        assert_eq!(range(4,8,16,64,64),Some([4,8,4,0]));
        assert!(range(1,0,4,64,64).is_none());
        assert!(range(0,60,8,64,64).is_none());
        assert!(range(u64::MAX,0,4,u64::MAX,64).is_none());
        assert!(!disjoint(&mut [(0,8),(4,12)]));
        assert!(disjoint(&mut [(8,12),(0,8)]));
    }
}
