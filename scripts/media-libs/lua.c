#include <stdio.h>
#include <lauxlib.h>
#include <lua.h>
#include <lualib.h>

static int add(lua_State *L) {
    lua_pushinteger(L, luaL_checkinteger(L, 1) + luaL_checkinteger(L, 2));
    return 1;
}

int main(void) {
    lua_State *L = luaL_newstate();
    luaL_openlibs(L);
    lua_register(L, "cadd", add);
    const char *code =
        "local t = {} for i = 1, 10 do t[#t + 1] = i * i end "
        "local s = table.concat(t, ',') "
        "local words = {} for w in ('vlc lua on bramble'):gmatch('%a+') do words[#words + 1] = w:upper() end "
        "return s, table.concat(words, ' '), cadd(40, 2), string.format('%.4f', math.sqrt(2)), _VERSION";
    if (luaL_dostring(L, code) != LUA_OK) {
        printf("lua error: %s\n", lua_tostring(L, -1));
        return 1;
    }
    printf("%s | %s | %s | %lld | %s\n", lua_tostring(L, -1), lua_tostring(L, -5), lua_tostring(L, -4), (long long)lua_tointeger(L, -3), lua_tostring(L, -2));
    int ok = lua_tointeger(L, -3) == 42;
    lua_close(L);
    return ok ? 0 : 1;
}
