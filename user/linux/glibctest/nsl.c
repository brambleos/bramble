/* Timed sleeps: nanosleep and clock_nanosleep must end on time. Run under a
 * waiting parent (zsh -c 'nsl; echo done'): with the timer disarmed on the
 * parking core a sleep there never ended on x86. */
#include <stdio.h>
#include <time.h>
#include <unistd.h>
static long ms(void){struct timespec t;clock_gettime(CLOCK_MONOTONIC,&t);return t.tv_sec*1000+t.tv_nsec/1000000;}
int main(void){
  long t0=ms();
  struct timespec ts={0,300000000};
  int r=nanosleep(&ts,0);
  printf("nsl: nanosleep r=%d took %ld ms\n",r,ms()-t0);
  fflush(stdout);
  t0=ms();
  r=clock_nanosleep(CLOCK_MONOTONIC,0,&ts,0);
  printf("nsl: clock_nanosleep r=%d took %ld ms\n",r,ms()-t0);
  return 0;}
