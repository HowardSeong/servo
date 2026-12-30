/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

// https://fs.spec.whatwg.org/

enum FileSystemWritableFileStreamMode { "siloed", "exclusive" };
dictionary FileSystemCreateWritableOptions {
    boolean keepExistingData = false;
    FileSystemWritableFileStreamMode mode = "siloed";
};

[Serializable, SecureContext, Exposed=(Window,Worker)]
interface FileSystemFileHandle : FileSystemHandle {
    [NewObject] Promise<FileSystemWritableFileStream> createWritable(optional FileSystemCreateWritableOptions options = {});
    [NewObject] Promise<File> getFile();
};
