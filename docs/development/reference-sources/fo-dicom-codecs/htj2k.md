# fo-dicom.Codecs HTJ2K Reference Source

Base revision [d026cec](https://github.com/Efferent-Health/fo-dicom.Codecs/commit/d026cecda31d5c0946e40e3ae4a4919a06260a66).
Each code block contains the complete file at the checkout-relative path
shown above it. The first four files form the reference build. The fifth
is the local regression test for stored precision and lossless recovery.
[Reference build instructions](../../codec-performance-validation.md#fo-dicomcodecs-reference-build)

The oversized fragment tail was fixed in the managed C# codec in upstream
commit 56a2da0, which is included in the base revision. In both the encode
and decode paths below, the codec copies exactly the number of bytes
reported by the native call before returning the rented array. The local
changes extend the C# and C++ boundary to pass buffer capacity and sample
layout explicitly. [Upstream pooled-buffer fix](https://github.com/Efferent-Health/fo-dicom.Codecs/commit/56a2da0)

[Upstream license](LICENSE.txt)

- [`Codec/DicomHtJpeg2000Codec.cs`](#managed-htj2k-codec)
- [`Native/Dicom.Imaging.Codec.HtJpeg2000.cpp`](#native-htj2k-exports)
- [`Native/Common/OpenJPH/interface/ojph_interface.cpp`](#openjph-bridge-implementation)
- [`Native/Common/OpenJPH/interface/ojph_interface.h`](#openjph-bridge-header)
- [`Tests/Unit/HtJpeg2000SampleUnitTest.cs`](#managed-regression-test)

## Managed HTJ2K Codec

`Codec/DicomHtJpeg2000Codec.cs`

```csharp
using System;
using System.Buffers;
using System.Runtime.InteropServices;
using CommunityToolkit.HighPerformance;
using FellowOakDicom.Imaging.Codec;
using FellowOakDicom.IO;
using FellowOakDicom.IO.Buffer;

namespace FellowOakDicom.Imaging.NativeCodec
{
    [StructLayout(LayoutKind.Sequential)]
    public unsafe struct Raw_outdata
    {
        public unsafe byte* buffer;
        public unsafe ulong size_outbuffer;
    }

    [StructLayout(LayoutKind.Sequential)]
    public unsafe struct Htj2k_outdata
    {
        public unsafe byte* buffer;
        public unsafe ulong size_outbuffer;
    }

    [StructLayout(LayoutKind.Sequential)]
    public unsafe struct Frameinfo
    {
        /// <summary>
        /// Width of the image, range [1, 65535].
        /// </summary>
        public ushort width;

        /// <summary>
        /// Height of the image, range [1, 65535].
        /// </summary>
        public ushort height;

        /// <summary>
        /// Number of bits per sample, range [2, 16]
        /// </summary>
        public byte bitsPerSample;

        /// <summary>
        /// Number of components contained in the frame, range [1, 255]
        /// </summary>
        public byte componentCount;

        /// <summary>
        /// true if signed, false if unsigned
        /// </summary>
        [MarshalAs(UnmanagedType.I1)] public bool isSigned;

        /// <summary>
        /// true if color transform is used, false if not
        /// </summary>
        [MarshalAs(UnmanagedType.I1)] public bool isUsingColorTransform;

        /// <summary>
        /// true if lossless, false is lossy
        /// </summary>
        [MarshalAs(UnmanagedType.I1)] public bool isReversible;
    }

    [Flags]
    public enum EncodeStatus
    {
        Success = 1,
        Failed = 0,
        Unknown = -1
    }

    public class DicomHtJpeg2000Params : DicomCodecParams
    {
        public DicomHtJpeg2000Params()
        {
        }

        public OPJ_PROG_ORDER ProgressionOrder { get; set; } = OPJ_PROG_ORDER.RPCL;
    }

    public abstract class DicomHtJpeg2000Codec : IDicomCodec
    {
        public string Name
        {
            get
            {
                return TransferSyntax.UID.Name;
            }
        }

        public abstract DicomTransferSyntax TransferSyntax { get; }

        public DicomCodecParams GetDefaultParameters()
        {
            return new DicomHtJpeg2000Params();
        }

        public abstract void Encode(
            DicomPixelData oldPixelData,
            DicomPixelData newPixelData,
            DicomCodecParams parameters);

        public abstract void Decode(
            DicomPixelData oldPixelData,
            DicomPixelData newPixelData,
            DicomCodecParams parameters);
    };

    public abstract class DicomHtJpeg2000NativeCodec : DicomHtJpeg2000Codec
    {
        [DllImport("Dicom.Native", EntryPoint = "InvokeHTJ2KEncodeFrame")]
        private static extern unsafe EncodeStatus EncodeFrame(ref Htj2k_outdata output, byte* source,
            ulong length, ref Frameinfo info, OPJ_PROG_ORDER order, ulong capacity, uint storageBytes,
            uint shift, uint planar);

        [DllImport("Dicom.Native", EntryPoint = "InvokeHTJ2KDecodeFrame")]
        private static extern unsafe void DecodeFrame(ref Raw_outdata output, byte* source,
            ulong length, ulong capacity, uint storageBytes, uint stored, int signed, uint components);

        // Encode HTJ2K for win_x64
        [DllImport("Dicom.Native.dll", CharSet = CharSet.Unicode, CallingConvention = CallingConvention.StdCall, EntryPoint = "InvokeHTJ2KEncode")]
        public static extern unsafe EncodeStatus InvokeHTJ2KEncode_win(ref Htj2k_outdata j2c_outinfo, byte* source, ulong sourceLength, ref Frameinfo frameinfo, OPJ_PROG_ORDER progressionOrder = OPJ_PROG_ORDER.PROG_UNKNOWN);

        // Decode HTJ2K for win_x64
        [DllImport("Dicom.Native.dll", CharSet = CharSet.Unicode, CallingConvention = CallingConvention.StdCall, EntryPoint = "InvokeHTJ2KDecode")]
        public static extern unsafe void InvokeHTJ2KDecode_win(ref Raw_outdata raw_outinfo, byte* source, ulong sourceLength);

        // Encode HTJ2k
        [DllImport("Dicom.Native", CharSet = CharSet.Unicode, CallingConvention = CallingConvention.StdCall, EntryPoint = "InvokeHTJ2KEncode")]
        public static extern unsafe EncodeStatus InvokeHTJ2KEncode(ref Htj2k_outdata j2c_outinfo, byte* source, ulong sourceLength, ref Frameinfo frameinfo, OPJ_PROG_ORDER progressionOrder = OPJ_PROG_ORDER.PROG_UNKNOWN);

        // Decode HTJ2k
        [DllImport("Dicom.Native", CharSet = CharSet.Unicode, CallingConvention = CallingConvention.StdCall, EntryPoint = "InvokeHTJ2KDecode")]
        public static extern unsafe void InvokeHTJ2KDecode(ref Raw_outdata raw_outinfo, byte* source, ulong sourceLength);

        /// <summary>
        /// Reads the decoded size the native decoder will produce, from the codestream's own
        /// SIZ marker. Mirrors HTJpeg2000DecodeStream term for term: width and height are the
        /// image extent minus the image offset, multiplied by the component count and by the
        /// bytes per sample taken from component zero's precision.
        /// </summary>
        /// <returns>
        /// false when the header cannot be read, in which case the caller must not reject:
        /// a guard that turned an unreadable header into a refusal would fail files the decoder
        /// handles today, which is a worse regression than the one it is closing.
        /// </returns>
        private static bool TryGetCodestreamLength(byte[] codestream, out ulong length)
        {
            length = 0;

            //SOC then SIZ, at fixed offsets. The native side hands these bytes straight to
            //ojph::codestream::read_headers, which expects a raw codestream laid out exactly
            //this way, so anything else is not something this decoder would have decoded.
            //Searching for the marker instead would risk matching 0xFF51 inside arbitrary
            //data and computing a size from it, which could refuse a perfectly good file.
            //43 bytes is the smallest prefix that still carries component zero's Ssiz, which
            //sits at 42; anything shorter cannot be read without going out of bounds here.
            if (codestream == null || codestream.Length < 43)
                return false;
            if (codestream[0] != 0xFF || codestream[1] != 0x4F)
                return false;
            if (codestream[2] != 0xFF || codestream[3] != 0x51)
                return false;

            //Big-endian, per the JPEG 2000 codestream syntax. Offsets are from the SIZ marker
            //at 2: Lsiz 4, Rsiz 6, Xsiz 8, Ysiz 12, XOsiz 16, YOsiz 20, then the four tile
            //fields, Csiz at 40 and component zero's Ssiz at 42.
            uint xsiz = ReadUInt32(codestream, 8);
            uint ysiz = ReadUInt32(codestream, 12);
            uint xosiz = ReadUInt32(codestream, 16);
            uint yosiz = ReadUInt32(codestream, 20);
            ushort csiz = (ushort)((codestream[40] << 8) | codestream[41]);

            if (xsiz <= xosiz || ysiz <= yosiz || csiz == 0)
                return false;

            //Ssiz carries the precision less one in its low seven bits; the high bit is the
            //sign flag and does not change the byte width.
            int bitsPerSample = (codestream[42] & 0x7F) + 1;
            ulong bytesPerSample = (ulong)((bitsPerSample + 8 - 1) / 8);

            length = (ulong)(xsiz - xosiz) * (ysiz - yosiz) * csiz * bytesPerSample;
            return true;
        }

        private static uint ReadUInt32(byte[] data, int offset)
        {
            return ((uint)data[offset] << 24) | ((uint)data[offset + 1] << 16) |
                   ((uint)data[offset + 2] << 8) | data[offset + 3];
        }

        public override void Encode(DicomPixelData oldPixelData, DicomPixelData newPixelData, DicomCodecParams parameters)
        {
            unsafe
            {
                if (Platform.Current == Platform.Type.unsupported)
                {
                    throw new InvalidOperationException("Unsupported OS Platform");
                }

                if (oldPixelData.PhotometricInterpretation == PhotometricInterpretation.PaletteColor &&
                        TransferSyntax == DicomTransferSyntax.HTJ2K)
                {
                    throw new DicomCodecException("HTJ2K is not supported for PALETTE COLOR images because quantization alters color lookup table indices. " +
                            "Use a lossless transfer syntax or convert the pixel data to RGB before encoding.");
                }

                if (oldPixelData.SamplesPerPixel > 1 || oldPixelData.PhotometricInterpretation == PhotometricInterpretation.PaletteColor)
                {
                    if (oldPixelData.PixelRepresentation == PixelRepresentation.Signed)
                        throw new DicomCodecException("HTJ2K color and palette encoding requires unsigned pixels.");
                }
                if ((oldPixelData.BitsAllocated != 8 && oldPixelData.BitsAllocated != 16) ||
                    oldPixelData.BitsStored == 0 || oldPixelData.HighBit >= oldPixelData.BitsAllocated ||
                    oldPixelData.HighBit + 1 < oldPixelData.BitsStored)
                    throw new DicomCodecException("Invalid HTJ2K input sample layout.");

                DicomHtJpeg2000Params jparams = (DicomHtJpeg2000Params)parameters;

                if (jparams == null)
                    jparams = (DicomHtJpeg2000Params)GetDefaultParameters();

                for (int frame = 0; frame < oldPixelData.NumberOfFrames; frame++)
                {
                    IByteBuffer frameData = oldPixelData.GetFrame(frame);

                    try
                    {
                        //Converting photmetricinterpretation YbrFull or YbrFull422 to RGB
                        if (oldPixelData.PhotometricInterpretation == PhotometricInterpretation.YbrFull)
                        {
                            frameData = PixelDataConverter.YbrFullToRgb(frameData);
                        }
                        else if (oldPixelData.PhotometricInterpretation == PhotometricInterpretation.YbrFull422)
                        {
                            frameData = PixelDataConverter.YbrFull422ToRgb(frameData, oldPixelData.Width);
                        }
                    }
                    catch (Exception ex)
                    {
                        Console.WriteLine("Cannot convert HTJ2K buffer data from PhotometricInterpretation = {0} to RGB => {1} => {2}", oldPixelData
                        .PhotometricInterpretation.ToString(), ex.Message, ex.StackTrace);
                    }

                    PinnedByteArray frameArray = new PinnedByteArray(frameData.Data);

                    Frameinfo frameinfo = new Frameinfo
                    {
                        width = oldPixelData.Width,
                        height = oldPixelData.Height,
                        bitsPerSample = (byte)oldPixelData.BitsStored,
                        componentCount = (byte)oldPixelData.SamplesPerPixel,
                        isSigned = oldPixelData.PixelRepresentation == PixelRepresentation.Signed,
                        isUsingColorTransform = oldPixelData.SamplesPerPixel > 1
                    };

                    if (newPixelData.Syntax.Equals(DicomTransferSyntax.HTJ2KLossless) || newPixelData.Syntax.Equals(DicomTransferSyntax.HTJ2KLosslessRPCL))
                        frameinfo.isReversible = true;
                    else
                        frameinfo.isReversible = false;

                    var progressionOrder = OPJ_PROG_ORDER.PROG_UNKNOWN;
                    if (newPixelData.Syntax.Equals(DicomTransferSyntax.HTJ2KLosslessRPCL))
                        progressionOrder = jparams.ProgressionOrder;

                    var pool = ArrayPool<byte>.Shared;
                    byte[] jpegHT2KData = pool.Rent(frameData.Data.Length);

                    try
                    {
                        Htj2k_outdata j2c_outinfo;

                        {
                            var planar = oldPixelData.SamplesPerPixel > 1 && oldPixelData.PlanarConfiguration == PlanarConfiguration.Planar;
                            var shift = (uint)(oldPixelData.HighBit + 1 - oldPixelData.BitsStored);
                            while (true)
                            {
                                EncodeStatus status;
                                fixed (byte* output = jpegHT2KData)
                                {
                                    j2c_outinfo = new Htj2k_outdata { buffer = output };
                                    status = EncodeFrame(ref j2c_outinfo, (byte*)frameArray.Pointer, (ulong)frameArray.Count,
                                        ref frameinfo, progressionOrder, (ulong)jpegHT2KData.Length,
                                        (uint)oldPixelData.BytesAllocated, shift, planar ? 1u : 0u);
                                }

                                if (status == EncodeStatus.Success) break;
                                if (j2c_outinfo.size_outbuffer <= (ulong)jpegHT2KData.Length || j2c_outinfo.size_outbuffer > int.MaxValue)
                                    throw new DicomCodecException("HTJ2K encoding failed.");
                                var larger = pool.Rent((int)j2c_outinfo.size_outbuffer);
                                pool.Return(jpegHT2KData);
                                jpegHT2KData = larger;
                            }

                            // The pooled array is returned to the pool in the finally block below, so it
                            // must not be handed over to the buffer: the array can be rented again and
                            // overwritten while this dataset still points at it. Copy it out at its exact
                            // size, the way DicomJpeg2000Codec already does.
                            var encoded = new byte[j2c_outinfo.size_outbuffer];
                            Buffer.BlockCopy(jpegHT2KData, 0, encoded, 0, (int)j2c_outinfo.size_outbuffer);

                            IByteBuffer buffer;

                            if (j2c_outinfo.size_outbuffer >= NativeTranscoderManager.MemoryBufferThreshold || oldPixelData.NumberOfFrames > 1)
                            {
                                buffer = new TempFileBuffer(encoded);
                                buffer = EvenLengthBuffer.Create(buffer);
                            }
                            else
                            {
                                buffer = new MemoryByteBuffer(encoded);
                            }

                            if (oldPixelData.NumberOfFrames == 1)
                                buffer = EvenLengthBuffer.Create(buffer);

                            if (frameinfo.isUsingColorTransform)
                            {
                                newPixelData.PhotometricInterpretation = frameinfo.isReversible
                                    ? PhotometricInterpretation.YbrRct : PhotometricInterpretation.YbrIct;
                                newPixelData.PlanarConfiguration = PlanarConfiguration.Interleaved;
                            }
                            newPixelData.HighBit = (ushort)(newPixelData.BitsStored - 1);
                            newPixelData.AddFrame(buffer);
                        }
                    }
                    catch (DicomCodecException d)
                    {
                        throw new DicomCodecException(d.Message + " => " + d.StackTrace);
                    }
                    catch (Exception e)
                    {
                        throw new DicomCodecException(e.Message + " => " + e.StackTrace);
                    }
                    finally
                    {
                        if (jpegHT2KData != null)
                        {
                            pool.Return(jpegHT2KData);
                            jpegHT2KData = null;
                        }

                        frameArray?.Dispose();
                        frameArray = null;
                    }
                }
            }
        }

        public override void Decode(DicomPixelData oldPixelData, DicomPixelData newPixelData, DicomCodecParams parameters)
        {
            try
            {
                if (Platform.Current == Platform.Type.unsupported)
                {
                    throw new InvalidOperationException("Unsupported OS Platform");
                }

                var uncompressedSize = newPixelData.Height * newPixelData.Width * newPixelData.SamplesPerPixel * newPixelData.BytesAllocated;

                for (int frame = 0; frame < oldPixelData.NumberOfFrames; frame++)
                {
                    IByteBuffer htjpeg2kData = oldPixelData.GetFrame(frame);


                    PinnedByteArray htjpeg2kArray = new PinnedByteArray(htjpeg2kData.Data);

                    var pool = ArrayPool<byte>.Shared;
                    byte[] frameData = pool.Rent(uncompressedSize > newPixelData.UncompressedFrameSize ? uncompressedSize : newPixelData.UncompressedFrameSize);

                    try
                    {
                        //The native decoder sizes its own output from the codestream's SIZ marker and
                        //memcpy's that many bytes into frameData, which was rented from the geometry the
                        //dataset declares. Neither side compares the two, so a codestream covering a
                        //larger extent than the declared geometry writes past the end of the rented array.
                        //Reject before the call rather than after, since by then the write has happened.
                        //Compare against the rented length rather than recomputing the declared size, so
                        //the check holds even where the sizing arithmetic above overflows. Only the
                        //larger-than case is rejected, and only when the extent was positively read, so a
                        //smaller codestream and an unparsable header both decode as they always have.
                        if (TryGetCodestreamLength(htjpeg2kData.Data, out ulong required) &&
                            required > (ulong)frameData.Length)
                            throw new DicomCodecException("Error in HTJ2K decode stream => output image is larger than the pixel buffer the dataset declares");

                        Raw_outdata raw_Outdata;

                        unsafe
                        {
                            fixed (byte * prawdata = frameData)
                            {
                                raw_Outdata = new Raw_outdata
                                {
                                    buffer = prawdata
                                };

                                DecodeFrame(ref raw_Outdata, (byte*)htjpeg2kArray.Pointer, (ulong)htjpeg2kArray.Count,
                                    (ulong)frameData.Length, (uint)newPixelData.BytesAllocated, newPixelData.BitsStored,
                                    (int)newPixelData.PixelRepresentation, newPixelData.SamplesPerPixel);
                                if (raw_Outdata.size_outbuffer == 0)
                                    throw new DicomCodecException("HTJ2K stream is incompatible with the destination pixel layout.");

                                // Same reason as in Encode: copy out of the pooled array before it goes
                                // back to the pool, and at the exact decoded size instead of the pool
                                // bucket size.
                                var decoded = new byte[raw_Outdata.size_outbuffer];
                                Buffer.BlockCopy(frameData, 0, decoded, 0, (int)raw_Outdata.size_outbuffer);

                                IByteBuffer buffer;
                                if ((int)raw_Outdata.size_outbuffer >= (int)NativeTranscoderManager.MemoryBufferThreshold || oldPixelData.NumberOfFrames > 1)
                                    buffer = new TempFileBuffer(decoded);
                                else
                                    buffer = new MemoryByteBuffer(decoded);

                                if (oldPixelData.NumberOfFrames == 1)
                                    buffer = EvenLengthBuffer.Create(buffer);

                                if (newPixelData.SamplesPerPixel == 3)
                                {
                                    if (oldPixelData.PhotometricInterpretation == PhotometricInterpretation.YbrFull)
                                        buffer = PixelDataConverter.YbrFullToRgb(buffer);
                                    newPixelData.PhotometricInterpretation = PhotometricInterpretation.Rgb;
                                    newPixelData.PlanarConfiguration = PlanarConfiguration.Interleaved;
                                }
                                newPixelData.HighBit = (ushort)(newPixelData.BitsStored - 1);
                                newPixelData.AddFrame(buffer);
                            }
                        }
                    }
                    catch (DicomCodecException e)
                    {
                        throw new DicomCodecException(e.Message + " => " + e.StackTrace);
                    }
                    catch (Exception e)
                    {
                        throw new DicomCodecException(e.Message + " => " + e.StackTrace);
                    }
                    finally
                    {
                        if (frameData != null)
                        {
                            pool.Return(frameData);
                            frameData = null;
                        }
                        if (htjpeg2kArray != null)
                        {
                            htjpeg2kArray.Dispose();
                            htjpeg2kArray = null;
                        }
                    }
                }
            }
            catch (DicomCodecException e)
            {
                throw new DicomCodecException(e.Message + " => " + e.StackTrace);
            }
        }
    }

    public class DicomHtJpeg2000LosslessRPCLCodec : DicomHtJpeg2000NativeCodec
    {
        public override DicomTransferSyntax TransferSyntax
        {
            get
            {
                return DicomTransferSyntax.HTJ2KLosslessRPCL;
            }
        }
    }

    public class DicomHtJpeg2000LosslessCodec : DicomHtJpeg2000NativeCodec
    {
        public override DicomTransferSyntax TransferSyntax
        {
            get
            {
                return DicomTransferSyntax.HTJ2KLossless;
            }
        }
    }

    public class DicomHtJpeg2000LossyCodec : DicomHtJpeg2000NativeCodec
    {
        public override DicomTransferSyntax TransferSyntax
        {
            get
            {
                return DicomTransferSyntax.HTJ2K;
            }
        }
    }
}
```

## Native HTJ2K Exports

`Native/Dicom.Imaging.Codec.HtJpeg2000.cpp`

```cpp
// Copyright (c) 2012-2026 fo-dicom contributors.
// Licensed under the Microsoft Public License (MS-PL).

#include <iostream>
#include <new>

#include "./Common/OpenJPH/interface/ojph_interface.h"

#if defined(_WIN32)
#define EXPORT_OpenJPH  __declspec(dllexport)

#elif defined(__linux__)
#define EXPORT_OpenJPH extern

#elif defined(__APPLE__)
#include "TargetConditionals.h"
    #ifdef TARGET_OS_MAC
        #define EXPORT_OpenJPH extern
    #endif
#endif

namespace Dicom {
namespace Imaging {
namespace Codec {

#ifdef __cplusplus

extern "C" {
#endif

EXPORT_OpenJPH EncodeStatus InvokeHTJ2KEncode(struct Htj2k_outdata* j2c_outinfo, const unsigned char *source, size_t sourceLength, const struct Frameinfo *finfo, ojph::PROGRESSION_ORDER progression_order)
{
    return HTJpeg2000EncodeStream(j2c_outinfo, source, sourceLength, finfo, progression_order,
        sourceLength, (finfo->bitsPerSample + 7) / 8, 0, false);
}

EXPORT_OpenJPH void InvokeHTJ2KDecode(struct Decoded_outdata* raw_outinfo, const unsigned char* source, size_t sourceLength)
{
    HTJpeg2000DecodeStream(raw_outinfo, source, sourceLength, SIZE_MAX, 0, 0, -1, 0);
}

EXPORT_OpenJPH EncodeStatus InvokeHTJ2KEncodeFrame(Htj2k_outdata* output, const unsigned char* source,
    size_t length, const Frameinfo* info, ojph::PROGRESSION_ORDER order, size_t capacity,
    unsigned storageBytes, unsigned shift, unsigned planar)
{
    output->size_outbuffer = 0;
    try {
        return HTJpeg2000EncodeStream(output, source, length, info, order, capacity, storageBytes, shift, planar != 0);
    } catch (const std::exception&) {
        return EncodeStatus::Failed;
    }
}

EXPORT_OpenJPH void InvokeHTJ2KDecodeFrame(Decoded_outdata* output, const unsigned char* source,
    size_t length, size_t capacity, unsigned storageBytes, unsigned stored, int isSigned, unsigned components)
{
    output->size_outbuffer = 0;
    try {
        HTJpeg2000DecodeStream(output, source, length, capacity, storageBytes, stored, isSigned, components);
    } catch (const std::exception&) {
        output->size_outbuffer = 0;
    }
}


#ifdef __cplusplus
}
#endif

}//Codec
}//Imaging
}//Dicom
```

## OpenJPH Bridge Implementation

`Native/Common/OpenJPH/interface/ojph_interface.cpp`

```cpp
#include <iostream>
#include <new>
#include <algorithm>
#include <climits>

#include "ojph_interface.h"
#include "encoded_buffer.h"

#include <vector>

using namespace ojph;
using namespace std;

EncodeStatus HTJpeg2000EncodeStream(Htj2k_outdata *j2c_outinfo, const unsigned char *source, size_t sourceLength, const Frameinfo *finfo, ojph::PROGRESSION_ORDER progression_order, size_t capacity, unsigned storageBytes, unsigned shift, bool planar)
{
    const unsigned precision = finfo->bitsPerSample;
    if (precision == 0 || precision > 16 || storageBytes < 1 || storageBytes > 2 ||
        precision + shift > 8 * storageBytes || !finfo->width || !finfo->height ||
        (finfo->componentCount != 1 && finfo->componentCount != 3) ||
        size_t(finfo->width) * finfo->height * finfo->componentCount * storageBytes > sourceLength)
        return EncodeStatus::Failed;
    size_t decompositions_ = 5;
    bool request_tlm_marker_ = true;
    bool set_tilepart_divisions_at_components_ = false;
    bool set_tilepart_divisions_at_resolutions_ = true;
    float quantizationStep_ = -1.0f;

    vector<Ipoint> downSamples_;
    Ipoint imageOffset_;
    Isize tileSize_;
    Ipoint tileOffset_;
    Isize blockDimensions_ = Isize(64, 64);

    downSamples_.resize(finfo->componentCount);
    for (int c = 0; c < finfo->componentCount; ++c)
    {
        downSamples_[c].x = 1;
        downSamples_[c].y = 1;
    }

    encoded_buffer encoder;
    encoder.open();

    // Setup image size parameters
    codestream codestream;
    param_siz siz = codestream.access_siz();
    siz.set_image_extent(point(finfo->width, finfo->height));
    ui8 num_comps = finfo->componentCount;

    siz.set_num_components(num_comps);

    for (int c = 0; c < num_comps; ++c)
    {
        siz.set_component(c, point(downSamples_[c].x, downSamples_[c].y), finfo->bitsPerSample, finfo->isSigned);
    }

    siz.set_image_offset(point(imageOffset_.x, imageOffset_.y));
    siz.set_tile_size(ojph::size(tileSize_.width, tileSize_.height));
    siz.set_tile_offset(point(tileOffset_.x, tileOffset_.y));

    // Setup encoding parameters
    ojph::param_cod cod = codestream.access_cod();
    cod.set_num_decomposition((ui32)decompositions_);
    cod.set_block_dims(blockDimensions_.width, blockDimensions_.height);

    const char *progOrders[] = {"LRCP", "RLCP", "RPCL", "PCRL", "CPRL"};
    switch (progression_order)
    {
        case ojph::PROGRESSION_ORDER::OJPH_PO_LRCP:
            cod.set_progression_order(progOrders[0]);
            break;
        case ojph::PROGRESSION_ORDER::OJPH_PO_RLCP:
            cod.set_progression_order(progOrders[1]);
            break;
        case ojph::PROGRESSION_ORDER::OJPH_PO_RPCL:
            cod.set_progression_order(progOrders[2]);
            break;
        case ojph::PROGRESSION_ORDER::OJPH_PO_PCRL:
            cod.set_progression_order(progOrders[3]);
            break;
        case ojph::PROGRESSION_ORDER::OJPH_PO_CPRL:
            cod.set_progression_order(progOrders[4]);
            break;
        default:
            break;
    }

    cod.set_color_transform(finfo->isUsingColorTransform);
    bool lossless = finfo->isReversible;

    cod.set_reversible(lossless);
    if (!lossless)
    {
        codestream.access_qcd().set_irrev_quant(quantizationStep_);
    }

    codestream.set_tilepart_divisions(set_tilepart_divisions_at_resolutions_, set_tilepart_divisions_at_components_);
    codestream.request_tlm_marker(request_tlm_marker_);
    codestream.set_planar(finfo->isUsingColorTransform == false);

    codestream.write_headers(&encoder);

    // Encode the image
    ui32 next_comp;
    line_buf *line = codestream.exchange(NULL, next_comp);
    const size_t width = finfo->width;
    const size_t height = finfo->height;
    const size_t components = finfo->componentCount;
    const unsigned mask = (1u << precision) - 1;
    const int sign = finfo->isSigned ? 1 << (precision - 1) : 0;
    std::vector<size_t> rows(components, 0);
    for (size_t n = 0; n < height * components; ++n)
    {
        const size_t c = next_comp;
        const size_t row = rows[c]++;
        const size_t stride = planar ? 1 : components;
        const size_t start = planar ? (c * height + row) * width : row * width * components + c;
        const unsigned char *input = source + start * storageBytes;
        for (size_t x = 0; x < width; ++x)
        {
            const unsigned char *p = input + x * stride * storageBytes;
            const unsigned word = storageBytes == 1 ? p[0] : p[0] | (unsigned(p[1]) << 8);
            const int value = int((word >> shift) & mask);
            line->i32[x] = (value ^ sign) - sign;
        }
        line = codestream.exchange(line, next_comp);
    }

    codestream.flush();
    EncodeStatus status;

    j2c_outinfo->size_outbuffer = encoder.getBuffer().size();
    if (j2c_outinfo->size_outbuffer <= capacity)
    {
        // The caller owns the output buffer and can retry at the reported size.
        memcpy(j2c_outinfo->j2c_buffer, encoder.getBuffer().data(), sizeof(unsigned char) * j2c_outinfo->size_outbuffer);
        status = EncodeStatus::Success;
    }
    else
    {
        status = EncodeStatus::Failed;
    }

    // cleanup
    codestream.close();
    encoder.close();

    return status;
}

void HTJpeg2000DecodeStream(Decoded_outdata *raw_outinfo, const unsigned char *source, size_t sourceLength, size_t capacity, unsigned storageBytes, unsigned stored, int expectedSign, unsigned expectedComponents)
{
    ojph::codestream codestream;
    ojph::mem_infile mem_file;
    mem_file.open((ui8 *)source, sourceLength);

    // read headers
    codestream.enable_resilience();
    codestream.read_headers(&mem_file);

    // getting and setting decoding parameters
    Frameinfo frameInfo;
    param_siz siz = codestream.access_siz();
    raw_outinfo->size_outbuffer = 0;
    const auto extent = siz.get_image_extent();
    const auto origin = siz.get_image_offset();
    if (extent.x <= origin.x || extent.y <= origin.y || extent.x - origin.x > 65535 ||
        extent.y - origin.y > 65535 || (siz.get_num_components() != 1 && siz.get_num_components() != 3))
        return;
    frameInfo.width = extent.x - origin.x;
    frameInfo.height = siz.get_image_extent().y - siz.get_image_offset().y;
    frameInfo.componentCount = siz.get_num_components();
    frameInfo.bitsPerSample = siz.get_bit_depth(0);
    frameInfo.isSigned = siz.is_signed(0);

    const unsigned precision = frameInfo.bitsPerSample;
    if (!stored) stored = precision;
    if (!storageBytes) storageBytes = (precision + 7) / 8;
    if (!stored || stored > precision || precision > 16 ||
        (storageBytes != 1 && storageBytes != 2) || stored > storageBytes * 8 ||
        (expectedSign >= 0 && frameInfo.isSigned != static_cast<bool>(expectedSign)) ||
        (expectedComponents && expectedComponents != frameInfo.componentCount))
        return;

    const size_t width = frameInfo.width;
    const size_t height = frameInfo.height;
    const size_t components = frameInfo.componentCount;
    for (unsigned c = 0; c < components; ++c)
    {
        if (siz.get_bit_depth(c) != precision || siz.is_signed(c) != frameInfo.isSigned ||
            siz.get_downsampling(c).x != 1 || siz.get_downsampling(c).y != 1)
            return;
    }
    const size_t destinationSize = width * height * components * storageBytes;
    if (destinationSize > capacity) return;
    const int lower = frameInfo.isSigned ? -(1 << (stored - 1)) : 0;
    const int upper = lower + (1 << stored) - 1;
    codestream.restrict_input_resolution(0, 0);
    codestream.set_planar(!codestream.access_cod().is_using_color_transform());
    codestream.create();

    std::vector<size_t> rows(components, 0);
    for (size_t n = 0; n < height * components; ++n)
    {
        ui32 c;
        line_buf *line = codestream.pull(c);
        const size_t start = rows[c]++ * width * components + c;
        unsigned char *out = raw_outinfo->raw_buffer + start * storageBytes;
        for (size_t x = 0; x < width; ++x)
        {
            const unsigned value = unsigned(std::max(lower, std::min(upper, line->i32[x])));
            unsigned char *p = out + x * components * storageBytes;
            p[0] = static_cast<unsigned char>(value);
            if (storageBytes == 2) p[1] = static_cast<unsigned char>(value >> 8);
        }
    }
    raw_outinfo->size_outbuffer = destinationSize;

    codestream.close();
    return;
}
```

## OpenJPH Bridge Header

`Native/Common/OpenJPH/interface/ojph_interface.h`

```cpp
#pragma once

#ifdef __cplusplus
    #include <cstdint>
    #include <cstddef>
#else
    #include <stdint.h>
#endif

#include "../openjph/ojph_arch.h"
#include "../openjph/ojph_file.h"
#include "../openjph/ojph_mem.h"
#include "../openjph/ojph_params.h"
#include "../codestream/ojph_params_local.h"
#include "../openjph/ojph_codestream.h"

struct Htj2k_outdata
{
    unsigned char* j2c_buffer;
    size_t size_outbuffer;
};

struct Decoded_outdata
{
    unsigned char* raw_buffer;
    size_t size_outbuffer;
};

struct Ipoint
{
    Ipoint(uint32_t x = 0, uint32_t y = 0) : x(x), y(y) {}
    uint32_t x;
    uint32_t y;
};

struct Isize
{
    Isize(uint32_t width = 0, uint32_t height = 0) : width(width), height(height) {}
    uint32_t width;
    uint32_t height;
};

struct Frameinfo
{
    /// <summary>
    /// Width of the image, range [1, 65535].
    /// </summary>
    uint16_t width{0};

    /// <summary>
    /// Height of the image, range [1, 65535].
    /// </summary>
    uint16_t height{0};

    /// <summary>
    /// Number of bits per sample, range [2, 16]
    /// </summary>
    uint8_t bitsPerSample{0};

    /// <summary>
    /// Number of components contained in the frame, range [1, 255]
    /// </summary>
    uint8_t componentCount{0};

    /// <summary>
    /// true if signed, false if unsigned
    /// </summary>
    bool isSigned{false};

    /// <summary>
    /// true if color transform is used, false if not
    /// </summary>
    bool isUsingColorTransform{false};

    /// <summary>
    /// true if lossless, false is lossy
    /// </summary>
    bool isReversible{true};
};

enum EncodeStatus
{
    Success = 1,
    Failed = 0,
    Unknown = -1
};

EncodeStatus HTJpeg2000EncodeStream(Htj2k_outdata* output, const unsigned char* source, size_t sourceLength, const Frameinfo* info, ojph::PROGRESSION_ORDER order, size_t capacity, unsigned storageBytes, unsigned shift, bool planar);
void HTJpeg2000DecodeStream(Decoded_outdata* output, const unsigned char* source, size_t sourceLength, size_t capacity, unsigned storageBytes, unsigned stored, int expectedSign, unsigned expectedComponents);
```

## Managed Regression Test

`Tests/Unit/HtJpeg2000SampleUnitTest.cs`

```csharp
using FellowOakDicom.Imaging.Codec;
using FellowOakDicom.IO.Buffer;
using Microsoft.VisualStudio.TestTools.UnitTesting;

namespace FellowOakDicom.Imaging.NativeCodec.Test
{
    [TestClass]
    public class HtJpeg2000SampleUnitTest
    {
        [TestMethod]
        [DataRow((ushort)8, (ushort)8, true)]
        [DataRow((ushort)16, (ushort)12, false)]
        [DataRow((ushort)16, (ushort)8, false)]
        public void LosslessUsesStoredPrecisionAndRestoresSamples(ushort allocated, ushort stored, bool signed)
        {
            new DicomSetupBuilder().RegisterServices(s => s.AddFellowOakDicom()
                .AddTranscoderManager<NativeTranscoderManager>()).SkipValidation().Build();
            var ds = new DicomDataset(DicomTransferSyntax.ExplicitVRLittleEndian);
            ds.AddOrUpdate(DicomTag.Rows, (ushort)128);
            ds.AddOrUpdate(DicomTag.Columns, (ushort)128);
            ds.AddOrUpdate(DicomTag.SamplesPerPixel, (ushort)1);
            ds.AddOrUpdate(DicomTag.PhotometricInterpretation, "MONOCHROME2");
            ds.AddOrUpdate(DicomTag.BitsAllocated, allocated);
            ds.AddOrUpdate(DicomTag.BitsStored, stored);
            ds.AddOrUpdate(DicomTag.HighBit, (ushort)(stored - 1));
            ds.AddOrUpdate(DicomTag.PixelRepresentation, (ushort)(signed ? 1 : 0));
            int stride = allocated / 8;
            var raw = new byte[128 * 128 * stride];
            for (int i = 0; i < 128 * 128; ++i)
            {
                int value = i & ((1 << stored) - 1);
                raw[i * stride] = (byte)value;
                if (stride == 2) raw[i * stride + 1] = (byte)(value >> 8);
            }
            DicomPixelData.Create(ds, true).AddFrame(new MemoryByteBuffer(raw));
            foreach (var syntax in new[] { DicomTransferSyntax.HTJ2KLossless, DicomTransferSyntax.HTJ2KLosslessRPCL })
            {
                var encoded = ds.Clone(syntax);
                byte header = DicomPixelData.Create(encoded).GetFrame(0).Data[42];
                Assert.AreEqual((int)stored, 1 + (header & 127));
                Assert.AreEqual(signed, (header & 128) != 0);
                var decoded = encoded.Clone(DicomTransferSyntax.ExplicitVRLittleEndian);
                CollectionAssert.AreEqual(raw, DicomPixelData.Create(decoded).GetFrame(0).Data);
            }
        }
    }
}
```
