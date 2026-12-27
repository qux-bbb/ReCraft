void switcher_big_l1(void) {
    edx = 0;
    eax = (rdi + 0xADDR);
    eax = ((edi >= 8) ? edx : eax);
    return;
}
