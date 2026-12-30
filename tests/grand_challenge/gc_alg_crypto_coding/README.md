# 密码实现与信道编码

## ALG-071 · 比特切片 AES-256-GCM

按 [FIPS 197](https://csrc.nist.gov/pubs/fips/197/final) 与
[SP 800-38D](https://csrc.nist.gov/pubs/sp/800/38/d/final) 实作 96 位 IV 和 128 位标签。
密钥扩展和最多八块并行的 SubBytes 用 Boyar–Peralta 布尔电路，
轮密钥异或用 Simd。GHASH 反转位序后作三次定长 64 位无进位乘法及两次多项式折叠。
设计参考 [BearSSL](https://bearssl.org/constanttime.html)。处理时间随公开长度线性增长。
固定输入长度下没有按密钥索引的查表。F13 优化属性仍被 E2001 阻塞。

每个实例使用独立测试密钥空间，IV 高 32 位为零，低 64 位递增，最多发放 2³² 次。
绑定实例的线性票据只能封装一次或销毁。open 先验证标签，失败保留密文。
Drop 用 volatile 写清空轮密钥。实例间无持久化去重，不可用相同密钥重建发送实例。
仅供互操作测试，未审计机器码恒时性或临时副本的擦除。

零输入向量与 141 字节跨批向量对照 Python cryptography 的 AESGCM.encrypt。
后者用递增字节密钥和消息、全零 IV 及 ASCII 附加数据 gc。
编译期摘要取第一组密文的前八字节，另用 500 组移位累加对照 GHASH 域乘法。

## ALG-072 · X25519 Montgomery 阶梯

`Ephemeral.new` 接收调用方提供的 32 字节，在分配的工作副本中按
[RFC 7748 第 5 节](https://www.rfc-editor.org/rfc/rfc7748#section-5)
固定标量的高低位。`public_key` 用基点 9，`agree` 接受对端 u 坐标并拒绝全零结果。
线性对象须恰好调用一次 `agree` 或 `discard`，释放前通过 volatile 写清除副本。
输入缓冲区与返回值仍归调用方保管。这里仅测试原始协商值，未包含认证、密钥派生或随机源。

域元素用五个基数 B = 2⁵¹ 的肢。五路独立 u128 乘积和先折叠 B⁵ ≡ 19，
总和小于 2¹⁰⁹，提取各路高位后做两次固定进位，低肢最多保留 57 的冗余。
输入忽略第 255 位，输出先判断加 19 的最高进位以规范化。
阶梯固定 255 轮，以异或掩码交换两个坐标对。逆元用公开固定指数 p−2。
这些是源码的控制流和访存约束，未审计机器码的恒定时间性质，
也不保证编译器生成的临时副本都已擦除。本用例仅作互操作测试。

[第 5.2 节](https://www.rfc-editor.org/rfc/rfc7748#section-5.2)两个 X25519 标量向量、
1 与 1000 次递推以及[第 6.1 节](https://www.rfc-editor.org/rfc/rfc7748#section-6.1)双向协商均逐字节比较。
百万次链由独立入口 `extended/alg_072` 从基点重算并检查三个里程碑，未并入常规矩阵。
三分配器和逐点 OOM 覆盖两端协商，编译期指纹取公开预期值的前八字节。
种子 72 的 500 组随机操作与基数 256 的独立长乘和逐字节减模比较，
另查肢界、加减互逆、平方差以及全零与非规范输入。

## ALG-073 · Ed25519 与批量验签

纯 Ed25519 采用 [RFC 8032 第 5.1 节](https://www.rfc-editor.org/rfc/rfc8032#section-5.1) 的
扩展坐标完备加法与带余因子 8 的验签等式。复用 ALG-072 域元素与 crypto_hash 的 SHA-512。
标量用四个 u64 肢，按位消化小端 SHA-512 输出，每次模加只做一次试减。
`Ed25519.sign` 从同一个 32 字节种子派生公钥和确定性签名。
`verify` 区分标量越界、验签等式不成立、非规范编码和点不在曲线上的错误，另拒绝小阶公钥。
只实现纯 Ed25519，未覆盖 ctx 或 ph，也未经侧信道、秘密擦除或生产安全审计。

`Batch.new(n)` 预留 1 至 2³¹−1 个方程的位置，`push` 立即解码并哈希，无需保留消息缓冲区。
小于 64 个方程时逐个验签，否则 `verify` 每次从 Random 效应重取各自 128 位的权重，
零权重返回错误。验证方须提供独立且不可预测的密码学随机源，测试使用固定种子的 Xoshiro256++。
公有等式右端的 2n 个乘积采用 Pippenger 分桶，窗口宽 w = ⌊log₂ n⌋−2，
按桶编号逆序累加后缀和。群运算次数 O(⌈253/w⌉ (n + 2ʷ + w))，空间 O(n)。
此计数不包含逐项哈希和解码。批量路径只返回总体结论。

[第 7.1 节](https://www.rfc-editor.org/rfc/rfc8032#section-7.1) 前三组公开向量逐字节检查公钥与签名，
并在三分配器和逐点 OOM 下跑 64 项混合批次。编译期指纹取第一组签名前八字节。
种子 73 的 500 组随机多标量乘将基点的前八个倍点分配给不同的系数，独立对照用
u128 求系数加权和后做一次二进制标量乘。另测 63、64、128 项的错误消息与窗口切换、
非规范点、S = L 和随机源返回零值。

## ALG-074 · ML-KEM-768 确定性互操作

按 [FIPS 203](https://csrc.nist.gov/pubs/fips/203/final) 的内部确定性接口生成密钥、封装及解封。
固定 k=3，q=3329，η₁=η₂=2，dᵤ=10，dᵥ=4。按行生成矩阵元素，采用七层 NTT、
二次因子上的基乘、8 路 i16 蝶形与加宽的 Barrett 约减，小跨度用标量收尾。
由 [FIPS 202](https://csrc.nist.gov/pubs/fips/202/final) 的 SHA-3 与 SHAKE 生成散列、矩阵和噪声。
使用 BitVec 编解码压缩系数，检查封装公钥的规范性。解封时重新封装，
按整段密文的比较结果在候选值和隐式拒绝输出间选择。
KemCoins 线性消费，Drop 以 volatile 写擦除 2400 字节解封密钥和海绵状态。
仅供公开向量功能验证，不提供生产熵源，未审计临时副本、时序和机器码。

以递增字节 00…3f 作 d‖z，40…5f 作 m。Python cryptography 的
MLKEM768PrivateKey.from_seed_bytes 生成公钥，OpenSSL pkeyutl -encap 用 hexikme 指定 m，
再由 cryptography 解封核对。对照公钥及密文的 SHA3-256 和完整共享值，摘要取共享值前八字节。
另用 hashlib 验证全零测试密文对应的 J(z‖c)、海绵填充边界和多次取流，
以 500 组朴素负循环乘法核对环乘。非规范公钥拒绝与线性票据遗漏分别验证。

## ALG-075 · Cauchy Reed-Solomon 分片恢复

`CauchyCode.new(k, m)` 要求数据和校验分片数均为正，合计最多 256。
k+m 片等宽字节按行连续存放，`shard` 直接借用其中一片。
前 k 行是单位阵，其余行为 GF(256) 中行号与列号异或值的乘法逆元，
约化多项式为 0x11D。乘加内核为每个系数构造两张半字节表，
每 16 个字节调用两次 `Simd.swizzle_dyn`，以标量乘法处理尾部。
本机 x86-64 Stage-0 的 `objdump -d` 显示 accumulate 内的两处调用都进入同一条含 `vpshufb` 的洗牌函数。
优化属性 F13 仍受[保留键诊断](../../../issues/0466-local-pipeline-profile-rejected-as-unknown-attribute/README.md)影响。

recover 先验证长度和可用片数，设缺失数据片数为 d。任意 d 个剩余校验行和 d 个
缺失数据列组成可逆子矩阵。对这个小矩阵原地求逆，直接按逆矩阵组合可用片，
再重建丢失校验行。幸存片永不作为临时空间。构造后不再分配内存。
片长 L 时编码 O(kmL)，恢复 O(d³ + kd² + km(L+1))，另有 O(min(k,m)²) 空间。
这里处理已标记的丢失，调用方负责识别数据损坏。

三分配器分别遍历 3+2 片的 32 个丢失集合，过多丢失时原缓冲区保持不变。
种子 75 的 500 轮使用 6+2 片和 1 至 33 字节片长，以独立多项式长除法及穷举逆元作对照。
编译期指纹取两个校验片首字节、向量边界和尾字节，另有[列表开销复现](../../../issues/0438-comptime-list-updates-exhaust-memory-budget/README.md)。

## ALG-076 · 带奇偶预编码的 LT 喷泉码

每块包含 2 到 62 个 u64 符号，额外生成两条交错奇偶校验。
`emit_packet` 和 `Fountain.accept` 仅凭相同的块宽和包种子重建系数行。
Xoshiro256++ 通过 Random 效应为鲁棒孤波分布（c = 0.1，δ = 0.05）
和 Floyd 无放回抽样提供随机数。度分布用 f64 计算，未验证不同数学库间的舍入一致性。
可生成任意多个包。接收方存储全部已收到的方程，不对重复包预先去重。

`recover` 在独立工作区将度为一的活动变量逐个消去。涟漪消失时，从最小正度行
选择一个变量失活，保留其在已剥离行中的系数。最后对失活变量执行二元消元，
并同步消去先前行中的相关系数。m 条方程、k 个源符号占 O(m) 个单字行，
每个主元扫描所有方程，总时间 O(mk)。系数矩阵欠秩时先报告 RankDeficient；
满秩后检测多余行的矛盾。失败不写输出，可继续接收并重试。

种子 76 的 500 轮测试在五个二元源符号上穷举所有 32 个输入，
以符合全部接收包的原文数判断解是否唯一。另测 64 个中间符号、冲突包与重复求解。
三分配器下每三个包丢一个，恢复出的六个符号与编译期记录比较。

## ALG-077 · 二元 BCH 信道纠错

`Bch.new(m, primitive, n, t)` 在编译期生成 GF(2ᵐ) 幂表与对数表。
本原多项式以二进制系数给出，例如 19 表示 x⁴ + x + 1。
依次取根 α¹ 到 α²ᵗ 的 Frobenius 共轭闭包，每个根只乘一次，
得到对应极小多项式的最小公倍式，并检查系数落在二元子域。
实现用一个 u64 保存码字，支持 m 为 2 到 6，周期为 2ᵐ−1。
可从高位缩短到 n 位，要求生成多项式的次数小于 n 且 n 不超过周期。

`encode` 用长除法生成低位校验码。`decode` 依次做伴随式计算、
Berlekamp–Massey、Chien 搜索、Forney 求值及重编码核对，耗时 O(nt+t²)。
定位多项式有重根、根落在已缩短的位置、错误幅度不为一或输入超宽时返回 null。
超过 t 位的错误可能落在另一合法码字的纠错半径内，此时无法保证恢复原文。

三分配器用例发送四个双错码字，对照编译期串行反馈寄存器生成的校验位。
种子 77 的 500 个任意接收字与枚举生成空间的最近邻比较。
对 (15,7,5) 码穷举全部 128 条消息与最多两处错误的组合；
另测 26 位缩短码三错和 63 位码四错。

## ALG-078 · Shamir 门限共享与 Berlekamp–Welch 分片纠错

[Shamir 共享](https://people.cs.pitt.edu/~litman/courses/cs2001/lectures/lecture-02-p612-shamir.pdf)用 ALG-075
的 GF(256) 表示，每轮共享一个合成字节。`Threshold.new(t,n)` 要求 1 ≤ t ≤ n ≤ 255。
`begin` 通过 Random 为 t−1 个非恒定项各取一个独立字节，允许最高项为零。
一次性 `Dealer` 必须调用 `publish` 向 1 至 n 号参与者分发，或调用 `discard` 放弃。
前者也会在离开时清空工作副本。测试注入确定性随机流，未提供生产随机源或侧信道防护。

`reconstruct(shares,e)` 先检查收到 m 份满足 t+2e ≤ m ≤ n、参数一致且参与者编号合法互异。
当 e = 0 时在零点作拉格朗日插值，并逐份检验多余样本。e > 0 时用
[Berlekamp–Welch 译码](https://web.stanford.edu/class/archive/cs/cs250/cs250.1254/lectureNotes/Lecture5-compressed.pdf)
解 Q(xᵢ) = yᵢ E(xᵢ)，其中 E 是 e 次首一多项式，Q 的次数小于 t+e。
误差少于 e 时定位多项式可不唯一，消元令自由变量为零，校验整除性后重算每个参与者的值。
`Recovered.rejected(x)` 报告实际差异，未参与者返回 null。
超出半径时若没有满足条件的码字则报错。若恰好靠近另一码字，单凭分片不能判明原值。
这组测试不提供会话认证。工作矩阵预留 O(n²) 字节，纠错耗时 O(m(t+2e)²)。

三分配器和逐点 OOM 校验 3/7 配置的全部单错和双错位置组合，
编译期指纹组合原字节和七个预期分片。种子 78 的 500 组样本在已知合成输入上
按幂次和独立的多项式长除法比较分片值，并逐个核对恢复结果与实际差异位置。
另测门限不足、纠错冗余不足、参数不匹配、重复编号、超出半径、255 人边界和遗漏消费的静态拒绝。

## ALG-079 · Argon2id

按 [RFC 9106 §3 与 §5.3](https://www.rfc-editor.org/rfc/rfc9106.html#section-5.3)
和 [RFC 7693 §3](https://www.rfc-editor.org/rfc/rfc7693.html#section-3) 验证版本 0x13 的公开互操作样例。
`Argon2id.new(Cost { memory, passes, lanes })` 返回一次性工作区，memory 单位为 KiB。
`derive_key(password, salt, secret, context, out)` 或 `cancel()` 消费一次。
盐至少 8 字节，输出至少 4 字节。调用者负责输入与输出缓冲区，参数须来自可信配置。
小内存数值仅供测试。本实现未经过安全审计。

BLAKE2b 按 LE32 前缀吸收参数，变长摘要构造每车道的两个起始块。
每个 Lane 单独分配，按块存储 128 个 u64，segment 借用精确的车道视图。
按四片顺序依次执行各车道，检查跨车道引用只读已完成的片，未启动多线程。
首轮前两片使用独立地址块，随后用前块取址。BlaMka 通过四路 SIMD 执行行列置换。
separated 约束末块与归约区，各车道及 BLAKE2b 状态在 Drop 中执行 volatile 清零。
不保证消除寄存器或编译器生成的临时副本。

逐字节核对 RFC 9106 §5.3 的 32 字节输出，首 8 字节小端值为 7815566754445091853。
另用 libargon2.so.1 的 argon2id_hash_raw 互操作向量覆盖内存取整、地址块换页、4/32/64/65 字节输出。
500 组随机块用标量四分之一轮和显式转置逐字核对 SIMD 压缩。
三分配器覆盖五个注入点，另在定长缓冲内核对退出后整个 8 KiB 工作矩阵为零。
[遗漏消费](reject/alg_079_linear/src/main.fl) 应报 E7409。流水线属性仍受 E2001 阻塞。

## ALG-080 · 二元 FRI 功能验证

按 [Ben-Sasson 等的 FRI 协议](https://drops.dagstuhl.de/entities/document/10.4230/LIPIcs.ICALP.2018.14)
做固定参数的测试实现。次数严格小于 B，B 为 2 至 2¹⁹ 的二次幂。在 998244353 域中调用
ALG-031 的 CosetDomain，偏移 3，求出 4B 个 Reed–Solomon 扩展值。
每轮对 x 和 −x 的值一起建叶，用 crypto_hash.blake3 生成 Merkle 树。
Fiat–Shamir 依次吸收次数界与各轮根，按偶部加挑战乘奇部折叠，在平方后的陪集继续。
折叠到常数后，将常数也纳入摘要，再取四个可重复的查询位置。

`verify_fri(root, bound, wire)` 以外部给定的初始根和次数界为准。
测试格式依次包含其余轮的根、最终常数、按查询和轮次排列的值对及兄弟散列。
域元素使用规范小端 u32，摘要使用 32 字节。叶、内部结点、初始状态、吸收根、吸收常数的
前缀分别为 0 至 4。验证器重建每条路径，在挑战点独立作直线插值，核对下一轮的值或最终常数。
拒绝长度错误、非规范元素、路径及跨轮不一致。仅覆盖本地测试格式，不声明生产安全参数。

种子 80 的 500 例用霍纳法逐点求值、递归建树和系数域折叠做独立对照。
固定例对 740 字节的两轮编码逐位注入 5920 个单比特传输错误，全部被拒绝。
另测 4096 点陪集、错误外部根和边界。三分配器金样例取升幂系数 [1,2,3,4]，
按编码长度 × 1000 + f(3) 得到 740142。

## 参考来源

- **ALG-071**：NIST [FIPS 197](https://csrc.nist.gov/pubs/fips/197/final)（AES）与 [SP 800-38D](https://csrc.nist.gov/pubs/sp/800/38/d/final)（GCM）；Joan Boyar & René Peralta (SEA 2010 / SEC 2012)；Thomas Pornin ([BearSSL](https://bearssl.org/constanttime.html))。互操作向量对照 Python `cryptography`。
- **ALG-072**：Daniel J. Bernstein (PKC 2006)；Peter L. Montgomery (1987)；[RFC 7748](https://www.rfc-editor.org/rfc/rfc7748)（X25519）。
- **ALG-073**：Daniel J. Bernstein et al. (CHES 2011 / *JCEN* 2012)；[RFC 8032](https://www.rfc-editor.org/rfc/rfc8032)（Ed25519）；Nicholas Pippenger (*SIAM J. Comput.* 1980)。
- **ALG-074**：NIST [FIPS 203](https://csrc.nist.gov/pubs/fips/203/final)（ML-KEM / CRYSTALS-Kyber）与 [FIPS 202](https://csrc.nist.gov/pubs/fips/202/final)（SHA-3 / SHAKE）。互操作向量对照 Python `cryptography` 与 OpenSSL。
- **ALG-075**：Irving S. Reed & Gustave Solomon (1960)；Johannes Blömer et al. (ICSI TR-95-048, 1995)；James S. Plank, Kevin M. Greenan & Ethan L. Miller (FAST 2013)。
- **ALG-076**：Michael Luby, *LT Codes* (FOCS 2002)；Amin Shokrollahi, *Raptor Codes* (*IEEE Trans. Inf. Theory* 2006，失活消元)。
- **ALG-077**：Alexis Hocquenghem (1959)；R. C. Bose & D. K. Ray-Chaudhuri (1960)；Elwyn R. Berlekamp (1968) & James L. Massey (1969)；Robert T. Chien (1964)；G. David Forney Jr. (1965)。
- **ALG-078**：Adi Shamir, *How to Share a Secret* (*CACM* 1979)；Lloyd R. Welch & Elwyn R. Berlekamp (1986)；Peter Gemmell & Madhu Sudan (*IPL* 1992)。
- **ALG-079**：Alex Biryukov, Daniel Dinu & Dmitry Khovratovich (EuroS&P 2016 / [RFC 9106](https://www.rfc-editor.org/rfc/rfc9106.html))；Jean-Philippe Aumasson et al. ([RFC 7693](https://www.rfc-editor.org/rfc/rfc7693.html)，BLAKE2b)。互操作向量另对照 `libargon2`。
- **ALG-080**：Eli Ben-Sasson, Iddo Bentov, Yinon Horesh & Michael Riabzev, *Fast Reed–Solomon Interactive Oracle Proofs of Proximity* (ICALP 2018)；Amos Fiat & Adi Shamir (CRYPTO 1986)。
- 汇总表见 [THIRD_PARTY_NOTICES.md](../../../THIRD_PARTY_NOTICES.md#6-grand-challenge-benchmark-suite-testsgrand_challenge)。
