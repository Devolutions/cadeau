# Third-party notices

The XMF library of Cadeau (`xmf.dll`, `libxmf.so` and `libxmf.dylib`) contains the third-party software below. The XPP library (`xpp.lib` and `libxpp.a`) contains only a part of it: the code from libjpeg-turbo, which is not in the XMF library, the crates `bytemuck`, `safe_arch` and `wide`, and the Rust standard library with the crates that it uses. Cadeau itself is distributed under the MIT license or the Apache License 2.0, at your option.

<!--
To list the crates again: `cargo tree -p xmf-ffi -p xpp-ffi -e normal --target all` in the `rust` directory.
Where a crate offers several licenses, this file has the text of one of them.
-->

## libvpx

The VP8 decoder and encoder, the VP9 encoder and the inverse transforms of the VP9 decoder are derived from [libvpx](https://chromium.googlesource.com/webm/libvpx) 1.10.0.

```text
Copyright (c) 2010, The WebM Project authors. All rights reserved.

Redistribution and use in source and binary forms, with or without
modification, are permitted provided that the following conditions are
met:

  * Redistributions of source code must retain the above copyright
    notice, this list of conditions and the following disclaimer.

  * Redistributions in binary form must reproduce the above copyright
    notice, this list of conditions and the following disclaimer in
    the documentation and/or other materials provided with the
    distribution.

  * Neither the name of Google, nor the WebM Project, nor the names
    of its contributors may be used to endorse or promote products
    derived from this software without specific prior written
    permission.

THIS SOFTWARE IS PROVIDED BY THE COPYRIGHT HOLDERS AND CONTRIBUTORS
"AS IS" AND ANY EXPRESS OR IMPLIED WARRANTIES, INCLUDING, BUT NOT
LIMITED TO, THE IMPLIED WARRANTIES OF MERCHANTABILITY AND FITNESS FOR
A PARTICULAR PURPOSE ARE DISCLAIMED. IN NO EVENT SHALL THE COPYRIGHT
HOLDER OR CONTRIBUTORS BE LIABLE FOR ANY DIRECT, INDIRECT, INCIDENTAL,
SPECIAL, EXEMPLARY, OR CONSEQUENTIAL DAMAGES (INCLUDING, BUT NOT
LIMITED TO, PROCUREMENT OF SUBSTITUTE GOODS OR SERVICES; LOSS OF USE,
DATA, OR PROFITS; OR BUSINESS INTERRUPTION) HOWEVER CAUSED AND ON ANY
THEORY OF LIABILITY, WHETHER IN CONTRACT, STRICT LIABILITY, OR TORT
(INCLUDING NEGLIGENCE OR OTHERWISE) ARISING IN ANY WAY OUT OF THE USE
OF THIS SOFTWARE, EVEN IF ADVISED OF THE POSSIBILITY OF SUCH DAMAGE.


Additional IP Rights Grant (Patents)
------------------------------------

"These implementations" means the copyrightable works that implement the WebM
codecs distributed by Google as part of the WebM Project.

Google hereby grants to you a perpetual, worldwide, non-exclusive, no-charge,
royalty-free, irrevocable (except as stated in this section) patent license to
make, have made, use, offer to sell, sell, import, transfer, and otherwise
run, modify and propagate the contents of these implementations of WebM, where
such license applies only to those patent claims, both currently owned by
Google and acquired in the future, licensable by Google that are necessarily
infringed by these implementations of WebM. This grant does not include claims
that would be infringed only as a consequence of further modification of these
implementations. If you or your agent or exclusive licensee institute or order
or agree to the institution of patent litigation or any other patent
enforcement activity against any entity (including a cross-claim or
counterclaim in a lawsuit) alleging that any of these implementations of WebM
or any code incorporated within any of these implementations of WebM
constitute direct or contributory patent infringement, or inducement of
patent infringement, then any patent rights granted to you under this License
for these implementations of WebM shall terminate as of the date such
litigation is filed.
```

## libwebm

The code that reads and writes WebM files is derived from [libwebm](https://chromium.googlesource.com/webm/libwebm).

```text
Copyright (c) 2010, Google Inc. All rights reserved.

Redistribution and use in source and binary forms, with or without
modification, are permitted provided that the following conditions are
met:

  * Redistributions of source code must retain the above copyright
    notice, this list of conditions and the following disclaimer.

  * Redistributions in binary form must reproduce the above copyright
    notice, this list of conditions and the following disclaimer in
    the documentation and/or other materials provided with the
    distribution.

  * Neither the name of Google nor the names of its contributors may
    be used to endorse or promote products derived from this software
    without specific prior written permission.

THIS SOFTWARE IS PROVIDED BY THE COPYRIGHT HOLDERS AND CONTRIBUTORS
"AS IS" AND ANY EXPRESS OR IMPLIED WARRANTIES, INCLUDING, BUT NOT
LIMITED TO, THE IMPLIED WARRANTIES OF MERCHANTABILITY AND FITNESS FOR
A PARTICULAR PURPOSE ARE DISCLAIMED. IN NO EVENT SHALL THE COPYRIGHT
HOLDER OR CONTRIBUTORS BE LIABLE FOR ANY DIRECT, INDIRECT, INCIDENTAL,
SPECIAL, EXEMPLARY, OR CONSEQUENTIAL DAMAGES (INCLUDING, BUT NOT
LIMITED TO, PROCUREMENT OF SUBSTITUTE GOODS OR SERVICES; LOSS OF USE,
DATA, OR PROFITS; OR BUSINESS INTERRUPTION) HOWEVER CAUSED AND ON ANY
THEORY OF LIABILITY, WHETHER IN CONTRACT, STRICT LIABILITY, OR TORT
(INCLUDING NEGLIGENCE OR OTHERWISE) ARISING IN ANY WAY OUT OF THE USE
OF THIS SOFTWARE, EVEN IF ADVISED OF THE POSSIBILITY OF SUCH DAMAGE.
```

## libopus

The Opus encoder is derived from [libopus](https://gitlab.xiph.org/xiph/opus) 1.6.1.

```text
Copyright 2001-2023 Xiph.Org, Skype Limited, Octasic,
                    Jean-Marc Valin, Timothy B. Terriberry,
                    CSIRO, Gregory Maxwell, Mark Borgerding,
                    Erik de Castro Lopo, Mozilla, Amazon

Redistribution and use in source and binary forms, with or without
modification, are permitted provided that the following conditions
are met:

- Redistributions of source code must retain the above copyright
notice, this list of conditions and the following disclaimer.

- Redistributions in binary form must reproduce the above copyright
notice, this list of conditions and the following disclaimer in the
documentation and/or other materials provided with the distribution.

- Neither the name of Internet Society, IETF or IETF Trust, nor the
names of specific contributors, may be used to endorse or promote
products derived from this software without specific prior written
permission.

THIS SOFTWARE IS PROVIDED BY THE COPYRIGHT HOLDERS AND CONTRIBUTORS
``AS IS'' AND ANY EXPRESS OR IMPLIED WARRANTIES, INCLUDING, BUT NOT
LIMITED TO, THE IMPLIED WARRANTIES OF MERCHANTABILITY AND FITNESS FOR
A PARTICULAR PURPOSE ARE DISCLAIMED. IN NO EVENT SHALL THE COPYRIGHT OWNER
OR CONTRIBUTORS BE LIABLE FOR ANY DIRECT, INDIRECT, INCIDENTAL, SPECIAL,
EXEMPLARY, OR CONSEQUENTIAL DAMAGES (INCLUDING, BUT NOT LIMITED TO,
PROCUREMENT OF SUBSTITUTE GOODS OR SERVICES; LOSS OF USE, DATA, OR
PROFITS; OR BUSINESS INTERRUPTION) HOWEVER CAUSED AND ON ANY THEORY OF
LIABILITY, WHETHER IN CONTRACT, STRICT LIABILITY, OR TORT (INCLUDING
NEGLIGENCE OR OTHERWISE) ARISING IN ANY WAY OUT OF THE USE OF THIS
SOFTWARE, EVEN IF ADVISED OF THE POSSIBILITY OF SUCH DAMAGE.

Opus is subject to the royalty-free patent licenses which are
specified at:

Xiph.Org Foundation:
https://datatracker.ietf.org/ipr/1524/

Microsoft Corporation:
https://datatracker.ietf.org/ipr/1914/

Broadcom Corporation:
https://datatracker.ietf.org/ipr/1526/
```

## filmcraft-vp9 and filmcraft-bitstream

The VP9 decoder is derived from the crates [filmcraft-vp9](https://crates.io/crates/filmcraft-vp9/0.9.0) and [filmcraft-bitstream](https://crates.io/crates/filmcraft-bitstream/0.9.0) 0.9.0, which are distributed under the MIT license or the Apache License 2.0. They name no copyright holder. The text of the [MIT license](#mit-license) is below.

## libjpeg-turbo

The conversions between BGRA and 8-bit YCoCg 4:2:0 replace C code that was a port of the SSE2 color conversions of [libjpeg-turbo](https://libjpeg-turbo.org), and are partly derived from it. They have been altered: they are written in Rust, with other formulas.

```text
Copyright (C) 1999-2006, MIYASAKA Masaru.

This software is provided 'as-is', without any express or implied
warranty.  In no event will the authors be held liable for any damages
arising from the use of this software.

Permission is granted to anyone to use this software for any purpose,
including commercial applications, and to alter it and redistribute it
freely, subject to the following restrictions:

1. The origin of this software must not be misrepresented; you must not
   claim that you wrote the original software. If you use this software
   in a product, an acknowledgment in the product documentation would be
   appreciated but is not required.
2. Altered source versions must be plainly marked as such, and must not be
   misrepresented as being the original software.
3. This notice may not be removed or altered from any source distribution.
```

## Rust crates

Some of them are only in the library for some systems.

| Crate | License | Copyright |
| --- | --- | --- |
| [adler2](https://github.com/oyvindln/adler2) | [MIT](#mit-license) | Not specified |
| [bitflags](https://github.com/bitflags/bitflags) | [MIT](#mit-license) | 2014 The Rust Project Developers |
| [bytemuck](https://github.com/Lokathor/bytemuck) | [Zlib](#zlib-license) | 2019 Daniel "Lokathor" Gee |
| [cfg-if](https://github.com/alexcrichton/cfg-if) | [MIT](#mit-license) | 2014 Alex Crichton |
| [crc32fast](https://github.com/srijs/rust-crc32fast) | [MIT](#mit-license) | 2018 Sam Rijs, Alex Crichton and contributors |
| [crossbeam-deque](https://github.com/crossbeam-rs/crossbeam/tree/master/crossbeam-deque) | [MIT](#mit-license) | 2019 The Crossbeam Project Developers |
| [crossbeam-epoch](https://github.com/crossbeam-rs/crossbeam/tree/master/crossbeam-epoch) | [MIT](#mit-license) | 2019 The Crossbeam Project Developers |
| [crossbeam-utils](https://github.com/crossbeam-rs/crossbeam/tree/master/crossbeam-utils) | [MIT](#mit-license) | 2019 The Crossbeam Project Developers |
| [errno](https://github.com/lambda-fairy/rust-errno) | [MIT](#mit-license) | 2014 Chris Wong |
| [fdeflate](https://github.com/image-rs/fdeflate) | [MIT](#mit-license) | Not specified |
| [flate2](https://github.com/rust-lang/flate2-rs) | [MIT](#mit-license) | 2014-2026 Alex Crichton |
| [libc](https://github.com/rust-lang/libc) | [MIT](#mit-license) | The Rust Project Developers |
| [linux-raw-sys](https://github.com/sunfishcode/linux-raw-sys) | [MIT](#mit-license) | Not specified |
| [miniz_oxide](https://github.com/Frommi/miniz_oxide/tree/master/miniz_oxide) | [MIT](#mit-license) | 2013-2014 RAD Game Tools and Valve Software<br>2010-2014 Rich Geldreich and Tenacious Software LLC<br>2017 Frommi<br>2017-2024 oyvindln |
| [png](https://github.com/image-rs/image-png) | [MIT](#mit-license) | 2015 nwin |
| [rayon-core](https://github.com/rayon-rs/rayon) | [MIT](#mit-license) | 2010 The Rust Project Developers |
| [rustix](https://github.com/bytecodealliance/rustix) | [MIT](#mit-license) | Not specified |
| [safe_arch](https://github.com/Lokathor/safe_arch) | [Zlib](#zlib-license) | 2020 Daniel "Lokathor" Gee |
| [simd-adler32](https://github.com/mcountryman/simd-adler32) | [MIT](#mit-license) | 2021 Marvin Countryman |
| [wide](https://github.com/Lokathor/wide) | [Zlib](#zlib-license) | 2020 Daniel "Lokathor" Gee |
| [windows-link](https://github.com/microsoft/windows-rs) | [MIT](#mit-license) | Microsoft Corporation |
| [windows-sys](https://github.com/microsoft/windows-rs) | [MIT](#mit-license) | Microsoft Corporation |

## Rust standard library

The library contains the [Rust](https://www.rust-lang.org) standard library and the crates that it uses, under the [MIT license](#mit-license):

| Software | Copyright |
| --- | --- |
| [Rust standard library](https://github.com/rust-lang/rust) | The Rust Project Developers (see <https://thanks.rust-lang.org>) |
| [its `backtrace` and `rustc-demangle`](https://github.com/rust-lang/backtrace-rs) | 2014 Alex Crichton |
| [its `mpmc` channels](https://github.com/crossbeam-rs/crossbeam) | 2019 The Crossbeam Project Developers |
| [addr2line](https://github.com/gimli-rs/addr2line) | 2016-2018 The gimli Developers |
| [gimli](https://github.com/gimli-rs/gimli) | 2015 The Rust Project Developers |
| [hashbrown](https://github.com/rust-lang/hashbrown) | 2016 Amanieu d'Antras |
| [memchr](https://github.com/BurntSushi/memchr) | 2015 Andrew Gallant |
| [object](https://github.com/gimli-rs/object) | 2015 The Gimli Developers |

It also uses some of the crates of the previous table. Its tables of characters come from the data of Unicode, under the [Unicode license](#unicode-license).

## License texts

### MIT license

```text
Permission is hereby granted, free of charge, to any
person obtaining a copy of this software and associated
documentation files (the "Software"), to deal in the
Software without restriction, including without
limitation the rights to use, copy, modify, merge,
publish, distribute, sublicense, and/or sell copies of
the Software, and to permit persons to whom the Software
is furnished to do so, subject to the following
conditions:

The above copyright notice and this permission notice
shall be included in all copies or substantial portions
of the Software.

THE SOFTWARE IS PROVIDED "AS IS", WITHOUT WARRANTY OF
ANY KIND, EXPRESS OR IMPLIED, INCLUDING BUT NOT LIMITED
TO THE WARRANTIES OF MERCHANTABILITY, FITNESS FOR A
PARTICULAR PURPOSE AND NONINFRINGEMENT. IN NO EVENT
SHALL THE AUTHORS OR COPYRIGHT HOLDERS BE LIABLE FOR ANY
CLAIM, DAMAGES OR OTHER LIABILITY, WHETHER IN AN ACTION
OF CONTRACT, TORT OR OTHERWISE, ARISING FROM, OUT OF OR
IN CONNECTION WITH THE SOFTWARE OR THE USE OR OTHER
DEALINGS IN THE SOFTWARE.
```

### Zlib license

```text
This software is provided 'as-is', without any express or implied warranty. In no event will the authors be held liable for any damages arising from the use of this software.

Permission is granted to anyone to use this software for any purpose, including commercial applications, and to alter it and redistribute it freely, subject to the following restrictions:

1. The origin of this software must not be misrepresented; you must not claim that you wrote the original software. If you use this software in a product, an acknowledgment in the product documentation would be appreciated but is not required.

2. Altered source versions must be plainly marked as such, and must not be misrepresented as being the original software.

3. This notice may not be removed or altered from any source distribution.
```

### Unicode license

```text
UNICODE LICENSE V3

COPYRIGHT AND PERMISSION NOTICE

Copyright © 1991-2024 Unicode, Inc.

NOTICE TO USER: Carefully read the following legal agreement. BY
DOWNLOADING, INSTALLING, COPYING OR OTHERWISE USING DATA FILES, AND/OR
SOFTWARE, YOU UNEQUIVOCALLY ACCEPT, AND AGREE TO BE BOUND BY, ALL OF THE
TERMS AND CONDITIONS OF THIS AGREEMENT. IF YOU DO NOT AGREE, DO NOT
DOWNLOAD, INSTALL, COPY, DISTRIBUTE OR USE THE DATA FILES OR SOFTWARE.

Permission is hereby granted, free of charge, to any person obtaining a
copy of data files and any associated documentation (the "Data Files") or
software and any associated documentation (the "Software") to deal in the
Data Files or Software without restriction, including without limitation
the rights to use, copy, modify, merge, publish, distribute, and/or sell
copies of the Data Files or Software, and to permit persons to whom the
Data Files or Software are furnished to do so, provided that either (a)
this copyright and permission notice appear with all copies of the Data
Files or Software, or (b) this copyright and permission notice appear in
associated Documentation.

THE DATA FILES AND SOFTWARE ARE PROVIDED "AS IS", WITHOUT WARRANTY OF ANY
KIND, EXPRESS OR IMPLIED, INCLUDING BUT NOT LIMITED TO THE WARRANTIES OF
MERCHANTABILITY, FITNESS FOR A PARTICULAR PURPOSE AND NONINFRINGEMENT OF
THIRD PARTY RIGHTS.

IN NO EVENT SHALL THE COPYRIGHT HOLDER OR HOLDERS INCLUDED IN THIS NOTICE
BE LIABLE FOR ANY CLAIM, OR ANY SPECIAL INDIRECT OR CONSEQUENTIAL DAMAGES,
OR ANY DAMAGES WHATSOEVER RESULTING FROM LOSS OF USE, DATA OR PROFITS,
WHETHER IN AN ACTION OF CONTRACT, NEGLIGENCE OR OTHER TORTIOUS ACTION,
ARISING OUT OF OR IN CONNECTION WITH THE USE OR PERFORMANCE OF THE DATA
FILES OR SOFTWARE.

Except as contained in this notice, the name of a copyright holder shall
not be used in advertising or otherwise to promote the sale, use or other
dealings in these Data Files or Software without prior written
authorization of the copyright holder.
```
