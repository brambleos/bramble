#include <cstdio>
#include <string>
#include <ebml/EbmlHead.h>
#include <ebml/EbmlStream.h>
#include <ebml/EbmlSubHead.h>
#include <ebml/EbmlVersion.h>
#include <ebml/StdIOCallback.h>
#include <matroska/KaxBlock.h>
#include <matroska/KaxCluster.h>
#include <matroska/KaxSegment.h>
#include <matroska/KaxSemantic.h>
#include <matroska/KaxTracks.h>
#include <matroska/KaxVersion.h>

using namespace libebml;
using namespace libmatroska;

int main(int argc, char **argv) {
    const char *path = argc > 1 ? argv[1] : "/usr/share/media-test/clip.mkv";
    try {
        StdIOCallback file(path, MODE_READ);
        EbmlStream stream(file);
        EbmlElement *head = stream.FindNextID(EBML_INFO(EbmlHead), UINT64_MAX);
        if (!head) {
            std::printf("no EBML header\n");
            return 1;
        }
        int upper = 0;
        EbmlElement *found = nullptr;
        head->Read(stream, EBML_CONTEXT(head), upper, found, true);
        std::string doctype = static_cast<const std::string &>(GetChild<EDocType>(*static_cast<EbmlHead *>(head)));
        file.setFilePointer(head->GetEndPosition());
        delete head;
        EbmlElement *segment = stream.FindNextID(EBML_INFO(KaxSegment), UINT64_MAX);
        if (!segment) {
            std::printf("no Segment\n");
            return 1;
        }
        int tracks = 0, clusters = 0, blocks = 0, keyframes = 0;
        std::string codecs;
        upper = 0;
        EbmlElement *l1 = stream.FindNextElement(EBML_CONTEXT(segment), upper, UINT64_MAX, true);
        while (l1 && upper <= 0) {
            bool read = false;
            if (EbmlId(*l1) == EBML_ID(KaxTracks)) {
                int up = 0;
                EbmlElement *f = nullptr;
                l1->Read(stream, EBML_CONTEXT(l1), up, f, true);
                read = true;
                for (EbmlElement *e : *static_cast<KaxTracks *>(l1)) {
                    if (EbmlId(*e) != EBML_ID(KaxTrackEntry)) continue;
                    auto *entry = static_cast<KaxTrackEntry *>(e);
                    tracks++;
                    codecs += (codecs.empty() ? "" : ",") + static_cast<const std::string &>(GetChild<KaxCodecID>(*entry));
                }
            } else if (EbmlId(*l1) == EBML_ID(KaxCluster)) {
                int up = 0;
                EbmlElement *f = nullptr;
                l1->Read(stream, EBML_CONTEXT(l1), up, f, true);
                read = true;
                clusters++;
                for (EbmlElement *e : *static_cast<KaxCluster *>(l1)) {
                    if (EbmlId(*e) == EBML_ID(KaxSimpleBlock)) {
                        blocks++;
                        if (static_cast<KaxSimpleBlock *>(e)->IsKeyframe()) keyframes++;
                    } else if (EbmlId(*e) == EBML_ID(KaxBlockGroup)) {
                        blocks++;
                    }
                }
            }
            if (read) file.setFilePointer(l1->GetEndPosition());
            else l1->SkipData(stream, EBML_CONTEXT(l1));
            delete l1;
            l1 = stream.FindNextElement(EBML_CONTEXT(segment), upper, UINT64_MAX, true);
        }
        delete segment;
        std::printf("%s %s doctype %s tracks %d codecs %s clusters %d blocks %d keyframes %d\n", EbmlCodeVersion.c_str(), KaxCodeVersion.c_str(),
                    doctype.c_str(), tracks, codecs.c_str(), clusters, blocks, keyframes);
        return tracks > 0 && blocks > 0 ? 0 : 1;
    } catch (const std::exception &e) {
        std::printf("error: %s\n", e.what());
        return 1;
    }
}
