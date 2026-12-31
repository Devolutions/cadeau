# Third-party notices

The XMF library of Cadeau (`xmf.dll`, `libxmf.so` and `libxmf.dylib`) contains the third-party software below. The XPP library (`xpp.lib` and `libxpp.a`) contains only a part of it: the conversions from libjpeg-turbo, which are not in the XMF library, the crates `bytemuck`, `safe_arch` and `wide`, and the Rust standard library with the crates that it uses. Cadeau itself is distributed under the MIT license or the Apache License 2.0, at your option.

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

## libwebp

The WebP images are derived from [libwebp](https://chromium.googlesource.com/webm/libwebp) 1.6.0.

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

## libopus

The Opus encoder and decoder are derived from [libopus](https://gitlab.xiph.org/xiph/opus) 1.6.1.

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

## libvorbis

The Vorbis decoder is derived from [libvorbis](https://gitlab.xiph.org/xiph/vorbis) 1.3.7.

```text
Copyright (c) 2002-2020 Xiph.org Foundation

Redistribution and use in source and binary forms, with or without
modification, are permitted provided that the following conditions
are met:

- Redistributions of source code must retain the above copyright
notice, this list of conditions and the following disclaimer.

- Redistributions in binary form must reproduce the above copyright
notice, this list of conditions and the following disclaimer in the
documentation and/or other materials provided with the distribution.

- Neither the name of the Xiph.org Foundation nor the names of its
contributors may be used to endorse or promote products derived from
this software without specific prior written permission.

THIS SOFTWARE IS PROVIDED BY THE COPYRIGHT HOLDERS AND CONTRIBUTORS
``AS IS'' AND ANY EXPRESS OR IMPLIED WARRANTIES, INCLUDING, BUT NOT
LIMITED TO, THE IMPLIED WARRANTIES OF MERCHANTABILITY AND FITNESS FOR
A PARTICULAR PURPOSE ARE DISCLAIMED.  IN NO EVENT SHALL THE FOUNDATION
OR CONTRIBUTORS BE LIABLE FOR ANY DIRECT, INDIRECT, INCIDENTAL,
SPECIAL, EXEMPLARY, OR CONSEQUENTIAL DAMAGES (INCLUDING, BUT NOT
LIMITED TO, PROCUREMENT OF SUBSTITUTE GOODS OR SERVICES; LOSS OF USE,
DATA, OR PROFITS; OR BUSINESS INTERRUPTION) HOWEVER CAUSED AND ON ANY
THEORY OF LIABILITY, WHETHER IN CONTRACT, STRICT LIABILITY, OR TORT
(INCLUDING NEGLIGENCE OR OTHERWISE) ARISING IN ANY WAY OUT OF THE USE
OF THIS SOFTWARE, EVEN IF ADVISED OF THE POSSIBILITY OF SUCH DAMAGE.
```

## openh264

The H.264 encoder is derived from [openh264](https://github.com/cisco/openh264).

```text
Copyright (c) 2013, Cisco Systems
All rights reserved.

Redistribution and use in source and binary forms, with or without modification,
are permitted provided that the following conditions are met:

* Redistributions of source code must retain the above copyright notice, this
  list of conditions and the following disclaimer.

* Redistributions in binary form must reproduce the above copyright notice, this
  list of conditions and the following disclaimer in the documentation and/or
  other materials provided with the distribution.

THIS SOFTWARE IS PROVIDED BY THE COPYRIGHT HOLDERS AND CONTRIBUTORS "AS IS" AND
ANY EXPRESS OR IMPLIED WARRANTIES, INCLUDING, BUT NOT LIMITED TO, THE IMPLIED
WARRANTIES OF MERCHANTABILITY AND FITNESS FOR A PARTICULAR PURPOSE ARE
DISCLAIMED. IN NO EVENT SHALL THE COPYRIGHT HOLDER OR CONTRIBUTORS BE LIABLE FOR
ANY DIRECT, INDIRECT, INCIDENTAL, SPECIAL, EXEMPLARY, OR CONSEQUENTIAL DAMAGES
(INCLUDING, BUT NOT LIMITED TO, PROCUREMENT OF SUBSTITUTE GOODS OR SERVICES;
LOSS OF USE, DATA, OR PROFITS; OR BUSINESS INTERRUPTION) HOWEVER CAUSED AND ON
ANY THEORY OF LIABILITY, WHETHER IN CONTRACT, STRICT LIABILITY, OR TORT
(INCLUDING NEGLIGENCE OR OTHERWISE) ARISING IN ANY WAY OUT OF THE USE OF THIS
SOFTWARE, EVEN IF ADVISED OF THE POSSIBILITY OF SUCH DAMAGE.
```

## AV1 specification

The AV1 encoder has the tables of the [AV1 specification](https://github.com/AOMediaCodec/av1-spec), which are also in libaom.

```text
Copyright (c) 2016, Alliance for Open Media. All rights reserved.

Redistribution and use in source and binary forms, with or without
modification, are permitted provided that the following conditions
are met:

1. Redistributions of source code must retain the above copyright
   notice, this list of conditions and the following disclaimer.

2. Redistributions in binary form must reproduce the above copyright
   notice, this list of conditions and the following disclaimer in
   the documentation and/or other materials provided with the
   distribution.

THIS SOFTWARE IS PROVIDED BY THE COPYRIGHT HOLDERS AND CONTRIBUTORS
"AS IS" AND ANY EXPRESS OR IMPLIED WARRANTIES, INCLUDING, BUT NOT
LIMITED TO, THE IMPLIED WARRANTIES OF MERCHANTABILITY AND FITNESS
FOR A PARTICULAR PURPOSE ARE DISCLAIMED. IN NO EVENT SHALL THE
COPYRIGHT HOLDER OR CONTRIBUTORS BE LIABLE FOR ANY DIRECT, INDIRECT,
INCIDENTAL, SPECIAL, EXEMPLARY, OR CONSEQUENTIAL DAMAGES (INCLUDING,
BUT NOT LIMITED TO, PROCUREMENT OF SUBSTITUTE GOODS OR SERVICES;
LOSS OF USE, DATA, OR PROFITS; OR BUSINESS INTERRUPTION) HOWEVER
CAUSED AND ON ANY THEORY OF LIABILITY, WHETHER IN CONTRACT, STRICT
LIABILITY, OR TORT (INCLUDING NEGLIGENCE OR OTHERWISE) ARISING IN
ANY WAY OUT OF THE USE OF THIS SOFTWARE, EVEN IF ADVISED OF THE
POSSIBILITY OF SUCH DAMAGE.
```

The Alliance for Open Media asks that implementations include its patent license:

```text
Alliance for Open Media Patent License 1.0

1. License Terms.

1.1. Patent License. Subject to the terms and conditions of this License, each
     Licensor, on behalf of itself and successors in interest and assigns,
     grants Licensee a non-sublicensable, perpetual, worldwide, non-exclusive,
     no-charge, royalty-free, irrevocable (except as expressly stated in this
     License) patent license to its Necessary Claims to make, use, sell, offer
     for sale, import or distribute any Implementation.

1.2. Conditions.

1.2.1. Availability. As a condition to the grant of rights to Licensee to make,
       sell, offer for sale, import or distribute an Implementation under
       Section 1.1, Licensee must make its Necessary Claims available under
       this License, and must reproduce this License with any Implementation
       as follows:

       a. For distribution in source code, by including this License in the
          root directory of the source code with its Implementation.

       b. For distribution in any other form (including binary, object form,
          and/or hardware description code (e.g., HDL, RTL, Gate Level Netlist,
          GDSII, etc.)), by including this License in the documentation, legal
          notices, and/or other written materials provided with the
          Implementation.

1.2.2. Additional Conditions. This license is directly from Licensor to
       Licensee.  Licensee acknowledges as a condition of benefiting from it
       that no rights from Licensor are received from suppliers, distributors,
       or otherwise in connection with this License.

1.3. Defensive Termination. If any Licensee, its Affiliates, or its agents
     initiates patent litigation or files, maintains, or voluntarily
     participates in a lawsuit against another entity or any person asserting
     that any Implementation infringes Necessary Claims, any patent licenses
     granted under this License directly to the Licensee are immediately
     terminated as of the date of the initiation of action unless 1) that suit
     was in response to a corresponding suit regarding an Implementation first
     brought against an initiating entity, or 2) that suit was brought to
     enforce the terms of this License (including intervention in a third-party
     action by a Licensee).

1.4. Disclaimers. The Reference Implementation and Specification are provided
     "AS IS" and without warranty. The entire risk as to implementing or
     otherwise using the Reference Implementation or Specification is assumed
     by the implementer and user. Licensor expressly disclaims any warranties
     (express, implied, or otherwise), including implied warranties of
     merchantability, non-infringement, fitness for a particular purpose, or
     title, related to the material. IN NO EVENT WILL LICENSOR BE LIABLE TO
     ANY OTHER PARTY FOR LOST PROFITS OR ANY FORM OF INDIRECT, SPECIAL,
     INCIDENTAL, OR CONSEQUENTIAL DAMAGES OF ANY CHARACTER FROM ANY CAUSES OF
     ACTION OF ANY KIND WITH RESPECT TO THIS LICENSE, WHETHER BASED ON BREACH
     OF CONTRACT, TORT (INCLUDING NEGLIGENCE), OR OTHERWISE, AND WHETHER OR
     NOT THE OTHER PARTY HAS BEEN ADVISED OF THE POSSIBILITY OF SUCH DAMAGE.

2. Definitions.

2.1. Affiliate.  "Affiliate" means an entity that directly or indirectly
     Controls, is Controlled by, or is under common Control of that party.

2.2. Control. "Control" means direct or indirect control of more than 50% of
     the voting power to elect directors of that corporation, or for any other
     entity, the power to direct management of such entity.

2.3. Decoder.  "Decoder" means any decoder that conforms fully with all
     non-optional portions of the Specification.

2.4. Encoder.  "Encoder" means any encoder that produces a bitstream that can
     be decoded by a Decoder only to the extent it produces such a bitstream.

2.5. Final Deliverable.  "Final Deliverable" means the final version of a
     deliverable approved by the Alliance for Open Media as a Final
     Deliverable.

2.6. Implementation.  "Implementation" means any implementation, including the
     Reference Implementation, that is an Encoder and/or a Decoder. An
     Implementation also includes components of an Implementation only to the
     extent they are used as part of an Implementation.

2.7. License. "License" means this license.

2.8. Licensee. "Licensee" means any person or entity who exercises patent
     rights granted under this License.

2.9. Licensor.  "Licensor" means (i) any Licensee that makes, sells, offers
     for sale, imports or distributes any Implementation, or (ii) a person
     or entity that has a licensing obligation to the Implementation as a
     result of its membership and/or participation in the Alliance for Open
     Media working group that developed the Specification.

2.10. Necessary Claims.  "Necessary Claims" means all claims of patents or
      patent applications, (a) that currently or at any time in the future,
      are owned or controlled by the Licensor, and (b) (i) would be an
      Essential Claim as defined by the W3C Policy as of February 5, 2004
      (https://www.w3.org/Consortium/Patent-Policy-20040205/#def-essential)
      as if the Specification was a W3C Recommendation; or (ii) are infringed
      by the Reference Implementation.

2.11. Reference Implementation. "Reference Implementation" means an Encoder
      and/or Decoder released by the Alliance for Open Media as a Final
      Deliverable.

2.12. Specification. "Specification" means the specification designated by
      the Alliance for Open Media as a Final Deliverable for which this
      License was issued.
```

## filmcraft-vp9 and filmcraft-bitstream

The VP9 decoder is derived from the crates [filmcraft-vp9](https://crates.io/crates/filmcraft-vp9/0.9.0) and [filmcraft-bitstream](https://crates.io/crates/filmcraft-bitstream/0.9.0) 0.9.0, which are distributed under the MIT license or the Apache License 2.0. They name no copyright holder. The text of the [MIT license](#mit-license) is below.

## libjpeg

The JPEG images are derived from [libjpeg-turbo](https://libjpeg-turbo.org) 3.2.2, which is derived from the libjpeg library of the Independent JPEG Group. The code has been altered: it is written in Rust, and only has a part of what the original library does. It is also partly derived from the SSE2 code of [libjpeg-turbo](#libjpeg-turbo), whose license is below.

This software is based in part on the work of the Independent JPEG Group.

```text
The authors make NO WARRANTY or representation, either express or implied,
with respect to this software, its quality, accuracy, merchantability, or
fitness for a particular purpose.  This software is provided "AS IS", and you,
its user, assume the entire risk as to its quality and accuracy.

This software is copyright (C) 1991-2020, Thomas G. Lane, Guido Vollbeding.
All Rights Reserved except as specified below.

Permission is hereby granted to use, copy, modify, and distribute this
software (or portions thereof) for any purpose, without fee, subject to these
conditions:
(1) If any part of the source code for this software is distributed, then this
README file must be included, with this copyright and no-warranty notice
unaltered; and any additions, deletions, or changes to the original files
must be clearly indicated in accompanying documentation.
(2) If only executable code is distributed, then the accompanying
documentation must state that "this software is based in part on the work of
the Independent JPEG Group".
(3) Permission for use of this software is granted only if the user accepts
full responsibility for any undesirable consequences; the authors accept
NO LIABILITY for damages of any kind.

These conditions apply to any software derived from or based on the IJG code,
not just to the unmodified library.  If you use our work, you ought to
acknowledge us.

Permission is NOT granted for the use of any IJG author's name or company name
in advertising or publicity relating to this software or products derived from
it.  This software may be referred to only as "the Independent JPEG Group's
software".

We specifically permit and encourage the use of this software as the basis of
commercial products, provided that all warranty or liability claims are
assumed by the product vendor.
```

## libjpeg-turbo

The conversions between BGRA and 8-bit YCoCg 4:2:0 replace C code that was a port of the SSE2 color conversions of [libjpeg-turbo](https://libjpeg-turbo.org), and are partly derived from it. They have been altered: they are written in Rust, with other formulas.

```text
Copyright 2009, 2012 Pierre Ossman <ossman@cendio.se> for Cendio AB
Copyright (C) 2009, 2012, 2016, 2020, 2024-2025, D. R. Commander.
Copyright (C) 2018, Matthias Räncker.
Copyright (C) 2023, Aliaksiej Kandracienka.
Based on the x86 SIMD extension for IJG JPEG library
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

### Encryption and signatures

AES, Ed25519 and SHA-256 come from [picky](https://github.com/Devolutions/picky-rs), which uses many crates. Only a small part of their code is in the library. A library that is built without the features `encryption` and `signatures` has none of them.

| Crate | License | Copyright |
| --- | --- | --- |
| [aes](https://github.com/RustCrypto/block-ciphers) | [MIT](#mit-license) | 2018-2024 The RustCrypto Project Developers<br>2018 Artyom Pavlov |
| [any_ascii](https://github.com/anyascii/anyascii) | [ISC](#isc-license) | 2020 Hunter WB |
| [base16ct](https://github.com/RustCrypto/formats) | [MIT](#mit-license) | 2014 Steve "Sc00bz" Thomas<br>2022-2025 The RustCrypto Project Developers |
| [base64](https://github.com/marshallpierce/rust-base64) | [MIT](#mit-license) | 2025 Alice Maz, Marshall Pierce |
| [base64ct](https://github.com/RustCrypto/formats) | [MIT](#mit-license) | 2014 Steve "Sc00bz" Thomas<br>2021-2025 The RustCrypto Project Developers |
| [bcrypt-pbkdf](https://github.com/RustCrypto/password-hashes) | [MIT](#mit-license) | 2019 Jack Grigg<br>2019-2026 The RustCrypto Project Developers |
| [block-buffer](https://github.com/RustCrypto/utils) | [MIT](#mit-license) | 2018-2025 The RustCrypto Project Developers |
| [block-padding](https://github.com/RustCrypto/utils) | [MIT](#mit-license) | 2018-2025 The RustCrypto Project Developers |
| [blowfish](https://github.com/RustCrypto/block-ciphers) | [MIT](#mit-license) | 2016-2024 The RustCrypto Project Developers |
| [byteorder](https://github.com/BurntSushi/byteorder) | [MIT](#mit-license) | 2015 Andrew Gallant |
| [cbc](https://github.com/RustCrypto/block-modes) | [MIT](#mit-license) | 2018-2022 RustCrypto Developers<br>2018 Artyom Pavlov |
| [chacha20](https://github.com/RustCrypto/stream-ciphers) | [MIT](#mit-license) | 2019-2026 The RustCrypto Project Developers |
| [cipher](https://github.com/RustCrypto/traits) | [MIT](#mit-license) | 2016-2025 RustCrypto Developers |
| [cmov](https://github.com/RustCrypto/utils) | [MIT](#mit-license) | 2022-2026 The RustCrypto Project Developers |
| [const-oid](https://github.com/RustCrypto/formats) | [MIT](#mit-license) | 2020-2026 The RustCrypto Project Developers |
| [cpubits](https://github.com/RustCrypto/utils) | [MIT](#mit-license) | 2023-2026 The RustCrypto Project Developers |
| [cpufeatures](https://github.com/RustCrypto/utils) | [MIT](#mit-license) | 2020-2026 The RustCrypto Project Developers |
| [crypto-bigint](https://github.com/RustCrypto/crypto-bigint) | [MIT](#mit-license) | 2021-2026 The RustCrypto Project Developers |
| [crypto-common](https://github.com/RustCrypto/traits) | [MIT](#mit-license) | 2021-2026 RustCrypto Developers |
| [crypto-primes](https://github.com/entropyxyz/crypto-primes) | [MIT](#mit-license) | 2022-* Bogdan Opanchuk |
| [ctr](https://github.com/RustCrypto/block-modes) | [MIT](#mit-license) | 2018-2022 RustCrypto Developers<br>2018 Artyom Pavlov |
| [ctutils](https://github.com/RustCrypto/utils) | [MIT](#mit-license) | 2025-2026 The RustCrypto Project Developers |
| [curve25519-dalek](https://github.com/dalek-cryptography/curve25519-dalek/tree/main/curve25519-dalek) | [BSD 3-Clause](#bsd-3-clause-license) | 2016-2021 isis agora lovecruft<br>2016-2021 Henry de Valence<br>2022-2026 Tony Arcieri<br>2022-2026 Michael Rosenberg<br>2025-2026 The Beneficial AI Foundation |
| [der](https://github.com/RustCrypto/formats) | [MIT](#mit-license) | 2020-2026 The RustCrypto Project Developers |
| [digest](https://github.com/RustCrypto/traits) | [MIT](#mit-license) | 2017-2025 RustCrypto Developers<br>2017 Artyom Pavlov |
| [ecdsa](https://github.com/RustCrypto/signatures) | [MIT](#mit-license) | 2018-2026 RustCrypto Developers |
| [ed25519](https://github.com/RustCrypto/signatures) | [MIT](#mit-license) | 2018-2026 RustCrypto Developers |
| [ed25519-dalek](https://github.com/dalek-cryptography/curve25519-dalek/tree/main/ed25519-dalek) | [BSD 3-Clause](#bsd-3-clause-license) | 2017-2019 isis agora lovecruft |
| [elliptic-curve](https://github.com/RustCrypto/traits) | [MIT](#mit-license) | 2020-2026 RustCrypto Developers |
| [ff](https://github.com/zkcrypto/ff) | [MIT](#mit-license) | 2017 Sean Bowe |
| [fiat-crypto](https://github.com/mit-plv/fiat-crypto) | [MIT](#mit-license) | 2015-2020 the fiat-crypto authors (see the AUTHORS file) |
| [getrandom](https://github.com/rust-random/getrandom) | [MIT](#mit-license) | 2018-2026 The rust-random Project Developers<br>2014 The Rust Project Developers |
| [group](https://github.com/zkcrypto/group) | [MIT](#mit-license) | Not specified |
| [hex](https://github.com/KokaKiwi/rust-hex) | [MIT](#mit-license) | 2013-2014 The Rust Project Developers<br>2015-2020 The rust-hex Developers |
| [hkdf](https://github.com/RustCrypto/KDFs) | [MIT](#mit-license) | 2015-2018 Vlad Filippov<br>2018-2021 RustCrypto Developers |
| [hmac](https://github.com/RustCrypto/MACs) | [MIT](#mit-license) | 2017 Artyom Pavlov |
| [hybrid-array](https://github.com/RustCrypto/hybrid-array) | [MIT](#mit-license) | 2022-2026 The RustCrypto Project Developers |
| [inout](https://github.com/RustCrypto/utils) | [MIT](#mit-license) | 2022-2025 The RustCrypto Project Developers<br>2022 Artyom Pavlov |
| [keccak](https://github.com/RustCrypto/sponges) | [MIT](#mit-license) | 2018-2026 The RustCrypto Project Developers |
| [lexical-sort](https://github.com/Aloso/lexical-sort) | [MIT](#mit-license) | 2020 Ludwig Stecher and contributors |
| [md-5](https://github.com/RustCrypto/hashes) | [MIT](#mit-license) | 2016-2026 The RustCrypto Project Developers<br>2016 Artyom Pavlov<br>2009-2013 Mozilla Foundation<br>2006-2009 Graydon Hoare |
| [ml-dsa](https://github.com/RustCrypto/signatures) | [MIT](#mit-license) | 2024-2026 RustCrypto Developers |
| [module-lattice](https://github.com/RustCrypto/KEMs) | [MIT](#mit-license) | 2024-2026 RustCrypto Developers |
| [num-traits](https://github.com/rust-num/num-traits) | [MIT](#mit-license) | 2014 The Rust Project Developers |
| [oid](https://github.com/UnnecessaryEngineering/oid) | [MIT](#mit-license) | 2019 Sean Bruton |
| [p256](https://github.com/RustCrypto/elliptic-curves) | [MIT](#mit-license) | 2020-2026 RustCrypto Developers |
| [p384](https://github.com/RustCrypto/elliptic-curves) | [MIT](#mit-license) | 2020-2021 RustCrypto Developers |
| [p521](https://github.com/RustCrypto/elliptic-curves) | [MIT](#mit-license) | 2020-2026 RustCrypto Developers |
| [pbkdf2](https://github.com/RustCrypto/password-hashes) | [MIT](#mit-license) | 2017 Artyom Pavlov<br>2018-2023 The RustCrypto Project Developers |
| [pem-rfc7468](https://github.com/RustCrypto/formats) | [MIT](#mit-license) | 2021-2025 The RustCrypto Project Developers |
| [picky](https://github.com/Devolutions/picky-rs) | [MIT](#mit-license) | Not specified |
| [picky-asn1](https://github.com/Devolutions/picky-rs) | [MIT](#mit-license) | Not specified |
| [picky-asn1-der](https://github.com/Devolutions/picky-rs) | [MIT](#mit-license) | Not specified |
| [picky-asn1-x509](https://github.com/Devolutions/picky-rs) | [MIT](#mit-license) | Not specified |
| [pkcs1](https://github.com/RustCrypto/formats) | [MIT](#mit-license) | 2021-2026 The RustCrypto Project Developers |
| [pkcs8](https://github.com/RustCrypto/formats) | [MIT](#mit-license) | 2020-2026 The RustCrypto Project Developers |
| [primefield](https://github.com/RustCrypto/elliptic-curves) | [MIT](#mit-license) | 2024-2026 RustCrypto Developers |
| [primeorder](https://github.com/RustCrypto/elliptic-curves) | [MIT](#mit-license) | 2020-2023 RustCrypto Developers |
| [rand](https://github.com/rust-random/rand) | [MIT](#mit-license) | 2018 Developers of the Rand project<br>2014 The Rust Project Developers |
| [rand_core](https://github.com/rust-random/rand_core) | [MIT](#mit-license) | 2018-2026 The Rand Project Developers |
| [rfc6979](https://github.com/RustCrypto/signatures) | [MIT](#mit-license) | 2018-2026 RustCrypto Developers |
| [rsa](https://github.com/RustCrypto/RSA) | [MIT](#mit-license) | Not specified |
| [sec1](https://github.com/RustCrypto/formats) | [MIT](#mit-license) | 2021-2026 The RustCrypto Project Developers |
| [serde](https://github.com/serde-rs/serde) | [MIT](#mit-license) | Not specified |
| [serde_bytes](https://github.com/serde-rs/bytes) | [MIT](#mit-license) | Not specified |
| [serde_core](https://github.com/serde-rs/serde) | [MIT](#mit-license) | Not specified |
| [sha1](https://github.com/RustCrypto/hashes) | [MIT](#mit-license) | 2016-2026 The RustCrypto Project Developers<br>2016 Artyom Pavlov<br>2009-2013 Mozilla Foundation<br>2006-2009 Graydon Hoare |
| [sha2](https://github.com/RustCrypto/hashes) | [MIT](#mit-license) | 2016-2026 The RustCrypto Project Developers<br>2016 Artyom Pavlov<br>2009-2013 Mozilla Foundation<br>2006-2009 Graydon Hoare |
| [sha3](https://github.com/RustCrypto/hashes) | [MIT](#mit-license) | 2020-2026 The RustCrypto Project Developers<br>2016-2023 Artyom Pavlov, Marek Kotewicz<br>2014 Sébastien Martini<br>2009-2013 Mozilla Foundation<br>2006-2009 Graydon Hoare |
| [shake](https://github.com/RustCrypto/XOFs) | [MIT](#mit-license) | 2026 The RustCrypto Project Developers |
| [signature](https://github.com/RustCrypto/traits) | [MIT](#mit-license) | 2018-2026 RustCrypto Developers |
| [spki](https://github.com/RustCrypto/formats) | [MIT](#mit-license) | 2021-2026 The RustCrypto Project Developers |
| [sponge-cursor](https://github.com/RustCrypto/utils) | [MIT](#mit-license) | 2026 The RustCrypto Project Developers |
| [subtle](https://github.com/dalek-cryptography/subtle) | [BSD 3-Clause](#bsd-3-clause-license) | 2016-2017 Isis Agora Lovecruft, Henry de Valence<br>2016-2024 Isis Agora Lovecruft |
| [thiserror](https://github.com/dtolnay/thiserror) | [MIT](#mit-license) | Not specified |
| [typenum](https://github.com/paholg/typenum) | [MIT](#mit-license) | 2014 Paho Lurie-Gregg |
| [wnaf](https://github.com/RustCrypto/elliptic-curves) | [MIT](#mit-license) | 2026 RustCrypto Developers<br>2018-2025 `group` crate developers |
| [x25519-dalek](https://github.com/dalek-cryptography/curve25519-dalek/tree/main/x25519-dalek) | [BSD 3-Clause](#bsd-3-clause-license) | 2017-2021 isis agora lovecruft<br>2019-2021 DebugSteven |
| [zeroize](https://github.com/RustCrypto/utils) | [MIT](#mit-license) | 2018-2026 The RustCrypto Project Developers |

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

### BSD 3-Clause license

```text
Redistribution and use in source and binary forms, with or without
modification, are permitted provided that the following conditions are
met:

1. Redistributions of source code must retain the above copyright
notice, this list of conditions and the following disclaimer.

2. Redistributions in binary form must reproduce the above copyright
notice, this list of conditions and the following disclaimer in the
documentation and/or other materials provided with the distribution.

3. Neither the name of the copyright holder nor the names of its
contributors may be used to endorse or promote products derived from
this software without specific prior written permission.

THIS SOFTWARE IS PROVIDED BY THE COPYRIGHT HOLDERS AND CONTRIBUTORS "AS
IS" AND ANY EXPRESS OR IMPLIED WARRANTIES, INCLUDING, BUT NOT LIMITED
TO, THE IMPLIED WARRANTIES OF MERCHANTABILITY AND FITNESS FOR A
PARTICULAR PURPOSE ARE DISCLAIMED. IN NO EVENT SHALL THE COPYRIGHT
HOLDER OR CONTRIBUTORS BE LIABLE FOR ANY DIRECT, INDIRECT, INCIDENTAL,
SPECIAL, EXEMPLARY, OR CONSEQUENTIAL DAMAGES (INCLUDING, BUT NOT LIMITED
TO, PROCUREMENT OF SUBSTITUTE GOODS OR SERVICES; LOSS OF USE, DATA, OR
PROFITS; OR BUSINESS INTERRUPTION) HOWEVER CAUSED AND ON ANY THEORY OF
LIABILITY, WHETHER IN CONTRACT, STRICT LIABILITY, OR TORT (INCLUDING
NEGLIGENCE OR OTHERWISE) ARISING IN ANY WAY OUT OF THE USE OF THIS
SOFTWARE, EVEN IF ADVISED OF THE POSSIBILITY OF SUCH DAMAGE.
```

### ISC license

```text
Permission to use, copy, modify, and/or distribute this software for any
purpose with or without fee is hereby granted, provided that the above
copyright notice and this permission notice appear in all copies.

THE SOFTWARE IS PROVIDED "AS IS" AND THE AUTHOR DISCLAIMS ALL WARRANTIES
WITH REGARD TO THIS SOFTWARE INCLUDING ALL IMPLIED WARRANTIES OF
MERCHANTABILITY AND FITNESS. IN NO EVENT SHALL THE AUTHOR BE LIABLE FOR
ANY SPECIAL, DIRECT, INDIRECT, OR CONSEQUENTIAL DAMAGES OR ANY DAMAGES
WHATSOEVER RESULTING FROM LOSS OF USE, DATA OR PROFITS, WHETHER IN AN
ACTION OF CONTRACT, NEGLIGENCE OR OTHER TORTIOUS ACTION, ARISING OUT OF
OR IN CONNECTION WITH THE USE OR PERFORMANCE OF THIS SOFTWARE.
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
