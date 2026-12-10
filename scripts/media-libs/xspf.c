#include <stdio.h>
#include <string.h>
#include <libxml/parser.h>
#include <libxml/tree.h>
#include <libxml/xmlversion.h>
#include <libxml/xpath.h>
#include <libxml/xpathInternals.h>

int main(int argc, char **argv) {
    LIBXML_TEST_VERSION
    xmlDocPtr doc = xmlReadFile(argc > 1 ? argv[1] : "/usr/share/media-test/playlist.xspf", NULL, XML_PARSE_NONET);
    if (!doc) {
        printf("playlist did not parse\n");
        return 1;
    }
    xmlXPathContextPtr ctx = xmlXPathNewContext(doc);
    xmlXPathRegisterNs(ctx, BAD_CAST "x", BAD_CAST "http://xspf.org/ns/0/");
    xmlXPathObjectPtr tracks = xmlXPathEvalExpression(BAD_CAST "/x:playlist/x:trackList/x:track", ctx);
    xmlChar *title = xmlXPathCastToString(xmlXPathEvalExpression(BAD_CAST "string(/x:playlist/x:title)", ctx));
    int n = tracks && tracks->nodesetval ? tracks->nodesetval->nodeNr : 0;
    long ms = 0;
    printf("libxml2 %s playlist \"%s\" tracks %d\n", xmlParserVersion, title, n);
    for (int i = 0; i < n; i++) {
        ctx->node = tracks->nodesetval->nodeTab[i];
        xmlChar *t = xmlXPathCastToString(xmlXPathEvalExpression(BAD_CAST "string(x:title)", ctx));
        xmlChar *loc = xmlXPathCastToString(xmlXPathEvalExpression(BAD_CAST "string(x:location)", ctx));
        double d = xmlXPathCastToNumber(xmlXPathEvalExpression(BAD_CAST "number(x:duration)", ctx));
        ms += (long)d;
        printf("track %d %s %s\n", i + 1, t, loc);
        xmlFree(t);
        xmlFree(loc);
    }
    printf("total %ld ms\n", ms);
    xmlFree(title);
    xmlXPathFreeObject(tracks);
    xmlXPathFreeContext(ctx);
    xmlFreeDoc(doc);
    xmlCleanupParser();
    return n == 3 ? 0 : 1;
}
