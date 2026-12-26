int tbl[8] = {1, 2, 3, 4, 5, 6, 7, 8};
extern int helper(int *);

int call_it(void) {
    return helper(&tbl[3]);
}
