/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

// https://fs.spec.whatwg.org/

enum FileSystemHandleKind { "file", "directory" };

[Serializable, SecureContext, Exposed=(Window,Worker)]
interface FileSystemHandle {
    readonly attribute FileSystemHandleKind kind;
    readonly attribute USVString name;
    [NewObject] Promise<undefined> remove(optional FileSystemRemoveOptions options = {});
    [NewObject] Promise<boolean> isSameEntry(FileSystemHandle other);
};
