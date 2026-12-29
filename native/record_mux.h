// Included by ffmpeg.cpp. The encoder is a separate, continuously running
// process. NUT transports packets and exact time bases, never a temporary file.
#include <cstdio>
#include <deque>
namespace {
using NotifyPart = void (*)(void*, uint32_t, uint64_t);
struct PacketFree { void operator()(AVPacket* p) const { av_packet_free(&p); } };
using Encoded = std::unique_ptr<AVPacket,PacketFree>;

struct PacketInput {
    AVFormatContext* ctx=nullptr;
    AVIOContext* io=nullptr;
    ~PacketInput() {
        avformat_close_input(&ctx);
        if (io) {av_freep(&io->buffer);avio_context_free(&io);}
    }
    static int read(void* handle,uint8_t* data,int len) {
        DWORD n=0;
        if (!ReadFile(handle,data,DWORD(len),&n,nullptr))
            return GetLastError()==ERROR_BROKEN_PIPE ? AVERROR_EOF : AVERROR(EIO);
        return n ? int(n) : AVERROR_EOF;
    }
    int open(HANDLE handle) {
        ctx=avformat_alloc_context();
        if(!ctx) throw std::bad_alloc();
        auto* buffer=static_cast<unsigned char*>(av_malloc(65536));
        if(!buffer) throw std::bad_alloc();
        io=avio_alloc_context(buffer,65536,0,handle,read,nullptr,nullptr);
        if(!io) {av_free(buffer);throw std::bad_alloc();}
        ctx->pb=io;ctx->flags|=AVFMT_FLAG_CUSTOM_IO;
        check(avformat_open_input(&ctx,nullptr,av_find_input_format("nut"),nullptr),"Read encoder output");
        int video=av_find_best_stream(ctx,AVMEDIA_TYPE_VIDEO,-1,-1,nullptr,0);
        check(video,"No encoded video");
        return video;
    }
};

struct RecordingFile {
    AVFormatContext* out=nullptr;
    HANDLE file=INVALID_HANDLE_VALUE;
    std::wstring path,tmp;
    uint64_t ceiling=0,pos=0,end=0,packets=0,unflushed=0;
    int64_t base=0;
    bool full=false;
    ~RecordingFile() {
        if(out) {
            if(out->pb) {av_freep(&out->pb->buffer);avio_context_free(&out->pb);}
            avformat_free_context(out);
        }
        if(file!=INVALID_HANDLE_VALUE) CloseHandle(file);
    }
    static int write(void* owner, const uint8_t* data, int n) {
        auto& self=*static_cast<RecordingFile*>(owner);
        if(self.ceiling && self.pos+uint64_t(n)>self.ceiling) return AVERROR(EFBIG);
        DWORD done=0;
        if(!WriteFile(self.file,data,DWORD(n),&done,nullptr) || done!=DWORD(n)) {
            self.full=GetLastError()==ERROR_DISK_FULL;
            return self.full ? AVERROR(ENOSPC) : AVERROR(EIO);
        }
        self.pos+=done;
        self.end=std::max(self.end,self.pos);
        return int(done);
    }
    static int64_t seek(void* owner,int64_t offset,int whence) {
        auto& self=*static_cast<RecordingFile*>(owner);
        if(whence==AVSEEK_SIZE) return self.end;
        LARGE_INTEGER at{},result{}; at.QuadPart=offset;
        if(!SetFilePointerEx(self.file,at,&result,whence&~AVSEEK_FORCE)) return AVERROR(EIO);
        self.pos=result.QuadPart;
        return result.QuadPart;
    }
    void open(const std::wstring& stem,UINT type,uint32_t part,uint64_t max,
              AVFormatContext* src,int64_t origin,AVRational rate) {
        const char* formats[]={"mp4","mov","matroska","webm"};
        const wchar_t* ext[]={L".mp4",L".mov",L".mkv",L".webm"};
        wchar_t suffix[48]{};
        if(max) swprintf(suffix,48,L"_Part%03u",part);
        path=stem+suffix+ext[type];
        tmp=stem+suffix+L".partial"+ext[type];
        ceiling=max;base=origin;
        if(GetFileAttributesW(path.c_str())!=INVALID_FILE_ATTRIBUTES) throw std::runtime_error("Output exists");
        file=CreateFileW(tmp.c_str(),GENERIC_WRITE,FILE_SHARE_READ,nullptr,CREATE_NEW,FILE_ATTRIBUTE_NORMAL,nullptr);
        if(file==INVALID_HANDLE_VALUE) throw std::runtime_error("Cannot create recording");
        check(avformat_alloc_output_context2(&out,nullptr,formats[type],nullptr),"Create container");
        uint8_t* buf=static_cast<uint8_t*>(av_malloc(65536));
        if(!buf) throw std::bad_alloc();
        out->pb=avio_alloc_context(buf,65536,1,this,nullptr,write,seek);
        if(!out->pb){av_free(buf);throw std::bad_alloc();}
        out->flags|=AVFMT_FLAG_CUSTOM_IO;
        for(unsigned i=0;i<src->nb_streams;++i) {
            auto st=avformat_new_stream(out,nullptr);
            if(!st) throw std::bad_alloc();
            auto p=st->codecpar;
            check(avcodec_parameters_copy(p,src->streams[i]->codecpar),"Copy stream");
            p->codec_tag=0;
            st->time_base=src->streams[i]->time_base;
            if(p->codec_type==AVMEDIA_TYPE_VIDEO) {
                st->avg_frame_rate=st->r_frame_rate=rate;
                p->color_range=AVCOL_RANGE_MPEG;p->color_primaries=AVCOL_PRI_BT709;
                p->color_trc=AVCOL_TRC_BT709;p->color_space=AVCOL_SPC_BT709;
                // NUT does not carry the decoded pixel format for compressed
                // VP9. Our NV12 (QSV) and yuv420p (libvpx) inputs both encode
                // profile 0. Without the bit depth and chroma format the MP4
                // muxer silently emits an empty vpcC box, even on success.
                if(p->codec_id==AV_CODEC_ID_VP9) {
                    p->format=AV_PIX_FMT_YUV420P;
                    p->profile=AV_PROFILE_VP9_0;
                }
                if(type<2 && p->codec_id==AV_CODEC_ID_HEVC) p->codec_tag=MKTAG('h','v','c','1');
            } else if(p->codec_id==AV_CODEC_ID_AAC) {
                p->frame_size=1024;
            } else if(p->codec_id==AV_CODEC_ID_OPUS && p->extradata_size>=12) {
                p->frame_size=960;
                // Only the original encoder start contributes a pre-skip.
                if(part>1) p->extradata[10]=p->extradata[11]=0;
                p->initial_padding=p->extradata[10]+(int(p->extradata[11])<<8);
            }
        }
        AVDictionary* opts=nullptr;
        if(type<2) {
            av_dict_set(&opts,"movflags","+hybrid_fragmented+frag_keyframe+delay_moov",0);
            av_dict_set(&opts,"frag_duration","1000000",0);
        } else av_dict_set(&opts,"cluster_time_limit","1000",0);
        int result=avformat_write_header(out,&opts);
        av_dict_free(&opts);check(result,"Write recording header");
    }
    bool fits(uint64_t size,uint64_t count) const {
        if(!ceiling || !packets) return true;
        // Account for interleaved packets still held by the muxer and the
        // growing MP4 sample tables, including very long low-rate recordings.
        const auto reserve=std::min<uint64_t>(64ull<<20,ceiling/16)+64*(packets+count);
        return end+unflushed+size+count*128+reserve<ceiling;
    }
    void append(AVFormatContext* src,int video,AVPacket* p,AVRational rate) {
        auto tb=src->streams[p->stream_index]->time_base;
        auto d=out->streams[p->stream_index];
        int64_t origin=av_rescale_q(base,src->streams[video]->time_base,tb);
        if(p->pts!=AV_NOPTS_VALUE) p->pts-=origin;
        if(p->dts!=AV_NOPTS_VALUE) p->dts-=origin;
        else p->dts=p->pts;
        if(p->stream_index==video) p->duration=av_rescale_q(1,av_inv_q(rate),tb);
        else if(!p->duration) {
            const auto c=d->codecpar;
            p->duration=av_rescale_q(c->codec_id==AV_CODEC_ID_AAC?1024:960,AVRational{1,c->sample_rate},tb);
        }
        av_packet_rescale_ts(p,tb,d->time_base);
        p->pos=-1;
        unflushed+=p->size+64;
        check(av_interleaved_write_frame(out,p),"Write recording");
        ++packets;
    }
    void flush() {
        auto before=end;
        avio_flush(out->pb);
        check(out->pb->error,"Flush recording");
        if(end>before) unflushed-=std::min(unflushed,end-before);
        if(!FlushFileBuffers(file)) throw std::runtime_error("Flush disk");
    }
    void finish() {
        check(av_write_trailer(out),"Close recording");
        flush();
        CloseHandle(file);file=INVALID_HANDLE_VALUE;
        if(!MoveFileW(tmp.c_str(),path.c_str())) throw std::runtime_error("Publish recording");
    }
};
} // namespace

EXPORT int hal_ff_record(HANDLE pipe,const wchar_t* stem,UINT type,uint64_t ceiling,int num,int den,
                         NotifyPart notify,void* state) {
    return guarded([&] {
        if(type>3 || num<1 || den<1) throw std::invalid_argument("Invalid recording");
        PacketInput input;
        int video=input.open(pipe);
        auto src=input.ctx;
        std::unique_ptr<RecordingFile> file;
        std::deque<Encoded> group;
        uint64_t bytes=0,frames=0;
        uint32_t part=0;
        int64_t start=AV_NOPTS_VALUE;
        const AVRational rate{num,den};
        auto commit=[&] {
            if(start==AV_NOPTS_VALUE) return;
            if(file && !file->fits(bytes,group.size())) {
                file->finish();file.reset();
            }
            if(!file) {
                file=std::make_unique<RecordingFile>();
                file->open(stem,type,++part,ceiling,src,start,rate);
                notify(state,part,frames);
            }
            const auto before=file->end;
            for(auto& p:group) {
                if(p->stream_index==video) ++frames;
                file->append(src,video,p.get(),rate);
            }
            file->unflushed-=std::min(file->unflushed,file->end-before);
            file->flush();
            notify(state,part,frames);
            bytes=0;group.clear();
        };
        for(;;) {
            Encoded p(av_packet_alloc()); if(!p) throw std::bad_alloc();
            const int r=av_read_frame(src,p.get());
            if(r==AVERROR_EOF) break;
            check(r,"Read recording packet");
            if(p->stream_index==video && (p->flags&AV_PKT_FLAG_KEY)) {
                commit();
                start=p->pts;
            }
            bytes+=p->size;
            if(bytes>512ull*1024*1024 || group.size()>=16384) throw std::runtime_error("No closed video GOP");
            group.emplace_back(std::move(p));
        }
        // PCM is fed on an independent clock. If video falls behind enough
        // to stop recording, the last GOP can contain seconds of extra audio.
        // Retain the packet covering the final picture, never trim video.
        for(auto it=group.rbegin();it!=group.rend();++it) {
            const auto& last=*it;
            if(last->stream_index!=video || last->pts==AV_NOPTS_VALUE) continue;
            const auto tb=src->streams[video]->time_base;
            const int64_t cutoff=last->pts+av_rescale_q(1,av_inv_q(rate),tb);
            std::erase_if(group,[&](const Encoded& p) {
                if(p->stream_index==video || p->pts==AV_NOPTS_VALUE ||
                   av_compare_ts(p->pts,src->streams[p->stream_index]->time_base,cutoff,tb)<0) return false;
                bytes-=p->size;
                return true;
            });
            break;
        }
        commit();
        if(!file) throw std::runtime_error("No keyframe received");
        file->finish();
        return 0;
    });
}
