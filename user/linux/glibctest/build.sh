set -e
mkdir -p out
gcc -O2 -fPIC -shared -o out/libgtls.so gtls.c
gcc -O2 -fPIC -shared -o out/libgdyn.so gdyn.c
g++ -O2 -fPIC -shared -o out/libgexc.so gexc.cc
gcc -O2 -fPIE -pie -pthread -o out/gtest gtest.c -Lout -lgtls -ldl -Wl,-rpath,/usr/lib/glibctest
g++ -O2 -fPIE -pie -pthread -o out/gexcept gexcept.cc -Lout -lgexc -Wl,-rpath,/usr/lib/glibctest
gcc -O2 -fPIE -pie -pthread -o out/gpi gpi.c
# ossmix, dspprobe and alsaossplay are not built here: they need the sound
# and ALSA headers of a Debian root, so the glibc-tests rule in the Makefile
# builds them inside the Firefox program tree (DEBIAN_ARCH=amd64 or arm64).
