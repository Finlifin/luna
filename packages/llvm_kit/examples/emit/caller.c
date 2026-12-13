#include <stdint.h>

extern int32_t weighted(int32_t x, int32_t y);

int main(void) {
    return weighted(7, -2) != 19 || weighted(-3, 11) != 2;
}
