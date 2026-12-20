/* Reset vector shared by the R3000A and EE. The fixture has 40 sectors.
 * Stream sectors 16..39, starting at the primary volume descriptor. */
.set noreorder
.set noat
.section .text.boot,"ax",@progbits
.globl reset
reset:
    mfc0    $t0, $15
    nop
    li      $t1, 0x1f
    beq     $t0, $t1, iop
    nop

    /* Enable EE DMAC and receive the destination chain on SIF0. */
    li      $t0, 0x1000e000
    li      $t1, 1
    sw      $t1, 0($t0)
    li      $t0, 0x1000c000
    li      $t1, 0x104
    sw      $t1, 0($t0)
1:
    lw      $t1, 0($t0)
    andi    $t1, $t1, 0x100
    bnez    $t1, 1b
    nop
    li      $sp, 0x01fff000
    jal     load_disc
    nop
    beqz    $v0, idle
    nop
    jr      $v0
    nop

iop:
    /* CDVD ReadDVD(16,24). Each frame is a 12-byte header, 2048 bytes
     * of data, and a 4-byte trailer. DMA3 places the frames at 0x4000. */
    li      $t0, 0x1f402000
    li      $t1, 16
    sb      $t1, 5($t0)
    sb      $zero, 5($t0)
    sb      $zero, 5($t0)
    sb      $zero, 5($t0)
    li      $t1, 24
    sb      $t1, 5($t0)
    sb      $zero, 5($t0)
    sb      $zero, 5($t0)
    sb      $zero, 5($t0)
    sb      $zero, 5($t0)
    sb      $zero, 5($t0)
    sb      $zero, 5($t0)
    li      $t1, 8
    sb      $t1, 4($t0)
    li      $t0, 0x1f801000
    li      $t1, 0x8000
    sw      $t1, 0xf0($t0)
    li      $t1, 0x4000
    sw      $t1, 0xb0($t0)
    li      $t1, (24 << 16) | 516
    sw      $t1, 0xb4($t0)
    li      $t1, 0x01000200
    sw      $t1, 0xb8($t0)

    /* Build paired IOP and EE tags. Transfer only each sector's payload,
     * to consecutive EE addresses starting at 0x1800000. */
    li      $t2, 0x1000
    li      $t3, 0x400c
    li      $t4, 0x01800000
    li      $t5, 0x10000080
    li      $t6, 512
    li      $t7, 24
2:
    addiu   $t7, $t7, -1
    bnez    $t7, 3f
    nop
    lui     $t1, 0x8000
    or      $t3, $t3, $t1
    li      $t5, 0x70000080
3:
    sw      $t3, 0($t2)
    sw      $t6, 4($t2)
    sw      $t5, 8($t2)
    sw      $t4, 12($t2)
    addiu   $t3, $t3, 2064
    addiu   $t4, $t4, 2048
    bnez    $t7, 2b
    addiu   $t2, $t2, 16

    /* R3000A load delay before inspecting DMA3.CHCR. */
    lui     $t2, 0x0100
4:
    lw      $t1, 0xb8($t0)
    nop
    and     $t1, $t1, $t2
    bnez    $t1, 4b
    nop
    li      $t1, 0x800
    sw      $t1, 0x570($t0)
    li      $t1, 0x1000
    sw      $t1, 0x52c($t0)
    li      $t1, 0x01000701
    sw      $t1, 0x528($t0)
idle:
    b       idle
    nop
