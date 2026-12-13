static __thread int value = 11;

int gtls_get(void)
{
    return value;
}

void gtls_set(int v)
{
    value = v;
}
