#include <stdio.h>
#include <tag_c.h>

int main(int argc, char **argv) {
    taglib_set_strings_unicode(1);
    TagLib_File *f = taglib_file_new(argc > 1 ? argv[1] : "/usr/share/media-test/tone.mp3");
    if (!f || !taglib_file_is_valid(f)) {
        printf("taglib could not open the file\n");
        return 1;
    }
    TagLib_Tag *tag = taglib_file_tag(f);
    const TagLib_AudioProperties *p = taglib_file_audioproperties(f);
    printf("title \"%s\" artist \"%s\" album \"%s\" length %d s rate %d channels %d\n", taglib_tag_title(tag), taglib_tag_artist(tag), taglib_tag_album(tag),
           taglib_audioproperties_length(p), taglib_audioproperties_samplerate(p), taglib_audioproperties_channels(p));
    taglib_tag_free_strings();
    taglib_file_free(f);
    return 0;
}
