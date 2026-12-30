/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

// https://fs.spec.whatwg.org/#api-filesystemwritablefilestream

enum WriteCommandType { "write", "seek", "truncate" };
dictionary WriteParams {
    required WriteCommandType type;
    unsigned long long? size;
    unsigned long long? position;
    BlobPart? data;
};

typedef (ArrayBuffer or ArrayBufferView or Blob or USVString or WriteParams) FileSystemWriteChunkType;

[SecureContext, Exposed=(Window,Worker)]
interface FileSystemWritableFileStream : WritableStream {
    readonly attribute FileSystemWritableFileStreamMode mode;
    [NewObject] Promise<undefined> write(FileSystemWriteChunkType data);
    [NewObject] Promise<undefined> seek([EnforceRange] unsigned long long position);
    [NewObject] Promise<undefined> truncate([EnforceRange] unsigned long long size);
};
