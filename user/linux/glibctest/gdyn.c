static __thread int value = 13;
static __thread char pad[5000];

int gdyn_get(void)
{
    return value + pad[4999];
}

void gdyn_set(int v)
{
    value = v;
}
