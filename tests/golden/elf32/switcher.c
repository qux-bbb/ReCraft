void switcher_l1(void) {
    edx = var_4;
    eax = 0xADDR;
    if ((edx - 1) <= 2) {
        eax = (edx + (edx * 4));
        eax += eax;
    }
    return;
}
