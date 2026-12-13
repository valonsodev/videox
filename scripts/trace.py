"""Summarize Vulkan API dump layer output from the headless GPU probe."""
from collections import Counter
import json
import re
import sys

calls = Counter()
images = Counter()
sizes = Counter()
with open(sys.argv[1]) as dump:
    for line in dump:
        if not line.startswith('vk'):
            continue
        name = line.partition('(')[0]
        if name.startswith(('vkCmdCopy', 'vkCmdDecodeVideo', 'vkCopyImageToMemory',
                            'vkCopyMemoryToImage', 'vkGetMemoryFd', 'vkMapMemory')):
            calls[name] += 1
        if name.startswith('vkCmdCopyBufferToImage'):
            target = 'unlabelled'
            width = None
            for field in dump:
                if not field.strip():
                    break
                if 'dstImage:' in field and '[' in field:
                    label = field.split('[')[1].split(']')[0]
                    target = re.sub(r':\d+$', '', label)
                if 'width:' in field:
                    width = int(field.split('=')[-1])
                if 'height:' in field and width:
                    height = int(field.split('=')[-1])
                    sizes[target] = max(sizes[target],width*height)
                    images[target] += 1
print(json.dumps(dict(calls=calls,upload_targets=images,max_upload_pixels=sizes),indent=2))
if not calls or any('ImageToBuffer' in name or 'ImageToMemory' in name for name in calls):
    sys.exit('Empty trace or GPU-to-host image transfer detected')
