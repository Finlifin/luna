.intel_syntax noprefix
.text
.globl combine
combine:
    mov rax, rdi
    add rax, rsi
    ret
.globl scale
scale:
    mov r9, rdi
    imul r9, rsi
    mov rax, r9
    ret
