Use edit for precise changes (edits[].oldText must match exactly).
When you change multiple separate locations in one file, use one edit call with multiple entries in edits[]. Do not make multiple edit calls.
The edit tool matches each edits[].oldText against the original file. It does not match against the file after earlier edits.
Do not emit overlapping or nested edits. Merge nearby changes into one edit.
Keep edits[].oldText as small as possible. It must stay unique in the file. Do not pad with large unchanged regions.