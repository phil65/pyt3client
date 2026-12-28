from importlib.metadata import version

import pyt3client
from pyt3client import tools


def test_the_public_names_exist() -> None:
    assert pyt3client.__version__ == version("pyt3client")
    for name in pyt3client.__all__:
        assert hasattr(pyt3client, name)


def test_the_tools_are_listed_once() -> None:
    names = [tool.name for tool in tools.ALL_TOOLS]
    assert len(names) == len(set(names)) == 69
    assert not tools.THREAD_LAUNCH.read_only
    assert tools.THREAD_LIST.read_only
    assert repr(tools.THREAD_LIST) == "ToolSpec(name='t3_thread_list', read_only=True)"
